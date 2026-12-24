#![allow(clippy::await_holding_lock)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::client::Client;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::engine::ENGINE_INFO_CAPABILITY;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{worker_subject, Network, NetworkConnectionState, Transport};
use durable_nats_sdk::promises::{task_fulfill, CreateOptions, PromiseClient};
use durable_nats_sdk::wire::{Value, VERSION};
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig, WorkerReadiness, WorkerTransport};
use futures::{Stream, StreamExt};
use serde_json::{json, Value as Json};
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context as LayerContext, SubscriberExt};
use tracing_subscriber::Layer;

const GROUP: &str = "outage";
const PROBE_ID: &str = "__durable_worker_readiness_probe__";
const STATE_CONNECTED: u8 = 0;
const STATE_DISCONNECTED: u8 = 1;

#[derive(Clone, Debug)]
struct RecordedRequest {
    kind: String,
    data: Json,
    at: Instant,
}

#[derive(Clone, Debug)]
struct LogRecord {
    level: Level,
    message: String,
    fields: String,
}

static LOGS: OnceLock<Arc<Mutex<Vec<LogRecord>>>> = OnceLock::new();
static TEST_SERIAL: Mutex<()> = Mutex::new(());

fn log_records() -> &'static Arc<Mutex<Vec<LogRecord>>> {
    LOGS.get_or_init(|| Arc::new(Mutex::new(Vec::new())))
}

struct CaptureLayer;

impl<S: Subscriber> Layer<S> for CaptureLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: LayerContext<'_, S>) {
        let mut visitor = LogVisitor::default();
        event.record(&mut visitor);
        log_records().lock().unwrap().push(LogRecord {
            level: *event.metadata().level(),
            message: visitor.message,
            fields: visitor.fields,
        });
    }
}

#[derive(Default)]
struct LogVisitor {
    message: String,
    fields: String,
}

impl Visit for LogVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields
                .push_str(&format!(" {}={value:?}", field.name()));
        }
    }
}

fn install_log_capture() {
    let subscriber = tracing_subscriber::registry()
        .with(CaptureLayer)
        .with(tracing_subscriber::filter::LevelFilter::DEBUG);
    let _ = tracing::subscriber::set_global_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
}

fn clear_logs() {
    log_records().lock().unwrap().clear();
}

fn logs() -> Vec<LogRecord> {
    log_records().lock().unwrap().clone()
}

fn log_count(level: Level, fragment: &str) -> usize {
    logs()
        .iter()
        .filter(|record| record.level == level && record.message.contains(fragment))
        .count()
}

fn field_value<'a>(record: &'a LogRecord, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    record
        .fields
        .split_whitespace()
        .find_map(|field| field.strip_prefix(&prefix))
}

fn failure_total(record: &LogRecord) -> u64 {
    match field_value(record, "failures") {
        None | Some("none") => 0,
        Some(failures) => failures
            .split(',')
            .filter_map(|entry| entry.rsplit(':').next())
            .filter_map(|count| count.parse::<u64>().ok())
            .sum(),
    }
}

fn serial_test_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_SERIAL
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn level_counts() -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for record in logs() {
        *counts.entry(record.level.as_str().to_owned()).or_insert(0) += 1;
    }
    counts
}

struct Gauge(Arc<AtomicUsize>);

impl Gauge {
    fn new(value: &Arc<AtomicUsize>) -> Self {
        value.fetch_add(1, Ordering::SeqCst);
        Self(value.clone())
    }
}

impl Drop for Gauge {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct DropGauge(Arc<AtomicUsize>);

impl Drop for DropGauge {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct OutageNetwork {
    inner: Arc<LocalNetwork>,
    state: Arc<AtomicU8>,
    delivery_tx: Arc<Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>>,
    subscribe_calls: Arc<AtomicUsize>,
    subscribe_fails: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    request_down: Arc<AtomicBool>,
    force_status: Arc<Mutex<Option<i32>>>,
    force_promise_get_status: Arc<Mutex<Option<i32>>>,
    listener_registration_down: Arc<AtomicBool>,
    notification_down: Arc<AtomicBool>,
    active_requests: Arc<AtomicUsize>,
    max_active_requests: Arc<AtomicUsize>,
    active_subscriptions: Arc<AtomicUsize>,
    max_active_subscriptions: Arc<AtomicUsize>,
}

impl OutageNetwork {
    fn new() -> Self {
        Self {
            inner: Arc::new(LocalNetwork::new()),
            state: Arc::new(AtomicU8::new(STATE_CONNECTED)),
            delivery_tx: Arc::new(Mutex::new(None)),
            subscribe_calls: Arc::new(AtomicUsize::new(0)),
            subscribe_fails: Arc::new(AtomicBool::new(false)),
            requests: Arc::new(Mutex::new(Vec::new())),
            request_down: Arc::new(AtomicBool::new(false)),
            force_status: Arc::new(Mutex::new(None)),
            force_promise_get_status: Arc::new(Mutex::new(None)),
            listener_registration_down: Arc::new(AtomicBool::new(false)),
            notification_down: Arc::new(AtomicBool::new(false)),
            active_requests: Arc::new(AtomicUsize::new(0)),
            max_active_requests: Arc::new(AtomicUsize::new(0)),
            active_subscriptions: Arc::new(AtomicUsize::new(0)),
            max_active_subscriptions: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn set_request_down(&self, down: bool) {
        self.request_down.store(down, Ordering::SeqCst);
    }

    fn set_force_status(&self, status: Option<i32>) {
        *self.force_status.lock().unwrap() = status;
    }

    fn set_force_promise_get_status(&self, status: Option<i32>) {
        *self.force_promise_get_status.lock().unwrap() = status;
    }

    fn set_listener_registration_down(&self, down: bool) {
        self.listener_registration_down
            .store(down, Ordering::SeqCst);
    }

    fn set_notification_down(&self, down: bool) {
        self.notification_down.store(down, Ordering::SeqCst);
    }

    fn set_subscribe_fails(&self, fails: bool) {
        self.subscribe_fails.store(fails, Ordering::SeqCst);
    }

    fn drop_delivery(&self) {
        self.state.store(STATE_DISCONNECTED, Ordering::SeqCst);
        self.delivery_tx.lock().unwrap().take();
    }

    fn restore_delivery(&self) {
        self.state.store(STATE_CONNECTED, Ordering::SeqCst);
    }

    fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn request_count(&self, kind: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.kind == kind)
            .count()
    }

    fn counts_by_kind(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for request in self.requests() {
            *counts.entry(request.kind).or_insert(0) += 1;
        }
        counts
    }

    fn spacings_ms(&self, kind: &str) -> Vec<u128> {
        let requests: Vec<Instant> = self
            .requests()
            .into_iter()
            .filter(|request| request.kind == kind)
            .map(|request| request.at)
            .collect();
        requests
            .windows(2)
            .map(|pair| pair[1].duration_since(pair[0]).as_millis())
            .collect()
    }

    fn subscribe_calls(&self) -> usize {
        self.subscribe_calls.load(Ordering::SeqCst)
    }

    fn active_subscriptions(&self) -> usize {
        self.active_subscriptions.load(Ordering::SeqCst)
    }

    fn max_active_subscriptions(&self) -> usize {
        self.max_active_subscriptions.load(Ordering::SeqCst)
    }

    fn active_requests(&self) -> usize {
        self.active_requests.load(Ordering::SeqCst)
    }

    fn max_active_requests(&self) -> usize {
        self.max_active_requests.load(Ordering::SeqCst)
    }

    fn listener_addresses(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|request| request.kind == "promise.register_listener")
            .filter_map(|request| {
                request
                    .data
                    .get("address")
                    .and_then(Json::as_str)
                    .map(str::to_owned)
            })
            .collect()
    }

    fn deliver(&self, payload: Vec<u8>) -> bool {
        self.delivery_tx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|tx| tx.send(payload).is_ok())
    }

    fn connection_state(&self) -> NetworkConnectionState {
        match self.state.load(Ordering::SeqCst) {
            STATE_CONNECTED => NetworkConnectionState::Connected,
            STATE_DISCONNECTED => NetworkConnectionState::Disconnected,
            _ => NetworkConnectionState::Closed,
        }
    }

    fn record_subscription(&self) {
        let active = self.active_subscriptions.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active_subscriptions
            .fetch_max(active, Ordering::SeqCst);
    }
}

fn counted_stream<S>(
    stream: S,
    counter: Arc<AtomicUsize>,
) -> Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>
where
    S: Stream<Item = Vec<u8>> + Send + 'static,
{
    let guard = DropGauge(counter);
    Box::pin(stream.map(move |item| {
        let _ = &guard;
        item
    }))
}

fn engine_info_response(request: &Json) -> String {
    json!({
        "kind": "engine.info",
        "head": {
            "corrId": request["head"]["corrId"].as_str().unwrap_or(""),
            "status": 200,
            "version": VERSION,
        },
        "data": {
            "protocolVersion": "1",
            "engineVersion": "test",
            "instanceId": "instance",
            "capabilities": [ENGINE_INFO_CAPABILITY],
            "scope": "responding_instance",
        },
    })
    .to_string()
}

fn status_response(request: &Json, status: i32) -> String {
    json!({
        "kind": request["kind"].as_str().unwrap_or(""),
        "head": {
            "corrId": request["head"]["corrId"].as_str().unwrap_or(""),
            "status": status,
            "version": VERSION,
        },
        "data": { "message": "scripted" },
    })
    .to_string()
}

#[async_trait]
impl Network for OutageNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let _active = Gauge::new(&self.active_requests);
        self.max_active_requests.fetch_max(
            self.active_requests.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        let request: Json = serde_json::from_str(&request_json)?;
        let kind = request["kind"].as_str().unwrap_or("").to_owned();
        self.requests.lock().unwrap().push(RecordedRequest {
            kind: kind.clone(),
            data: request["data"].clone(),
            at: Instant::now(),
        });

        if self.request_down.load(Ordering::SeqCst) {
            return Err(ClientError::NetworkError(anyhow::anyhow!(
                "request transport down"
            )));
        }
        if kind == "engine.info" {
            return Ok(engine_info_response(&request));
        }
        if kind == "task.fulfill" {
            if let Some(status) = *self.force_status.lock().unwrap() {
                return Ok(status_response(&request, status));
            }
        }
        if kind == "promise.get" {
            if let Some(status) = *self.force_promise_get_status.lock().unwrap() {
                return Ok(status_response(&request, status));
            }
        }
        if kind == "promise.register_listener"
            && self.listener_registration_down.load(Ordering::SeqCst)
        {
            return Err(ClientError::NetworkError(anyhow::anyhow!(
                "listener registration down"
            )));
        }
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        if self.notification_down.load(Ordering::SeqCst)
            && (subject.starts_with("_INBOX") || subject.starts_with("_LOCAL_INBOX"))
        {
            return Err(ClientError::NetworkError(anyhow::anyhow!(
                "notification path down"
            )));
        }
        if subject == worker_subject(GROUP) {
            if self.subscribe_fails.load(Ordering::SeqCst) {
                return Err(ClientError::NetworkError(anyhow::anyhow!(
                    "subscribe failed"
                )));
            }
            self.subscribe_calls.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = mpsc::unbounded_channel();
            *self.delivery_tx.lock().unwrap() = Some(tx);
            self.record_subscription();
            return Ok(counted_stream(
                UnboundedReceiverStream::new(rx),
                self.active_subscriptions.clone(),
            ));
        }

        let stream = self.inner.subscribe(subject).await?;
        self.record_subscription();
        Ok(counted_stream(stream, self.active_subscriptions.clone()))
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        self.connection_state()
    }
}

struct RunningWorker {
    worker: Arc<Worker>,
    shutdown: Arc<Notify>,
    task: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl RunningWorker {
    async fn start(worker: Worker) -> Self {
        let worker = Arc::new(worker);
        let shutdown = Arc::new(Notify::new());
        let task = tokio::spawn({
            let worker = worker.clone();
            let shutdown = shutdown.clone();
            async move {
                worker
                    .start_until(async move { shutdown.notified().await })
                    .await
            }
        });
        Self {
            worker,
            shutdown,
            task: Some(task),
        }
    }

    async fn wait_for(&self, predicate: impl Fn(WorkerReadiness) -> bool) {
        for _ in 0..100_000 {
            if predicate(self.worker.readiness()) {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("readiness condition not met: {:?}", self.worker.readiness());
    }

    async fn stop(&mut self) {
        self.shutdown.notify_one();
        let task = self.task.take().unwrap();
        for _ in 0..100_000 {
            if task.is_finished() {
                task.await.unwrap().unwrap();
                return;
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

fn test_worker(network: Arc<OutageNetwork>, registry: Registry, ttl: i64) -> Worker {
    let transport = Arc::new(Transport::new(network.clone(), GROUP));
    let mut config = WorkerConfig::new("nats://unused", GROUP, "outage-worker", ttl);
    config.required_capabilities = BTreeSet::from([ENGINE_INFO_CAPABILITY.to_owned()]);
    Worker::new(config, registry, transport, Arc::new(DependencyMap::new()))
        .with_delivery_network(network)
}

async fn start_healthy(network: Arc<OutageNetwork>, registry: Registry, ttl: i64) -> RunningWorker {
    let running = RunningWorker::start(test_worker(network, registry, ttl)).await;
    running
        .wait_for(|readiness| readiness == WorkerReadiness::Healthy)
        .await;
    running
}

fn execute_payload(id: &str, version: i32) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "kind": "execute",
        "data": { "task": { "id": id, "version": version } }
    }))
    .unwrap()
}

async fn deliver_when_ready(network: &OutageNetwork, payload: Vec<u8>) {
    for _ in 0..100_000 {
        if network.deliver(payload.clone()) {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("delivery subscription did not become ready");
}

async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

async fn advance(duration: Duration) {
    tokio::time::advance(duration).await;
    settle().await;
}

async fn advance_waiter(duration: Duration) {
    tokio::task::yield_now().await;
    tokio::time::advance(duration).await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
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

fn print_request_counts(scenario: &str, network: &OutageNetwork) {
    for (kind, count) in network.counts_by_kind() {
        println!("OUTAGE_MEASURE scenario={scenario} kind={kind} count={count}");
    }
}

fn print_spacings(scenario: &str, network: &OutageNetwork, kind: &str) {
    let spacings = network.spacings_ms(kind);
    println!("OUTAGE_MEASURE scenario={scenario} spacing_kind={kind} spacings_ms={spacings:?}");
}

fn print_logs(scenario: &str) {
    println!(
        "OUTAGE_MEASURE scenario={scenario} levels={:?}",
        level_counts()
    );
    for record in logs() {
        if record.level <= Level::INFO {
            println!(
                "OUTAGE_MEASURE scenario={scenario} level={} message={} fields={}",
                record.level, record.message, record.fields
            );
        }
    }
}

fn print_resources(scenario: &str, network: &OutageNetwork) {
    assert_eq!(network.active_requests(), 0, "{scenario}");
    println!(
        "OUTAGE_MEASURE scenario={scenario} active_requests={} max_active_requests={} active_subscriptions={} max_active_subscriptions={} subscribe_calls={}",
        network.active_requests(),
        network.max_active_requests(),
        network.active_subscriptions(),
        network.max_active_subscriptions(),
        network.subscribe_calls()
    );
}

async fn measure_idle_request_outage() {
    let scenario = "request_down_idle";
    let network = Arc::new(OutageNetwork::new());
    let mut running = start_healthy(network.clone(), Registry::new(), 1_000).await;
    network.set_request_down(true);
    network.clear_requests();
    clear_logs();

    advance_steps(Duration::from_secs(10), Duration::from_millis(100)).await;
    print_request_counts(scenario, &network);
    print_spacings(scenario, &network, "promise.get");
    print_logs(scenario);
    print_resources(scenario, &network);

    network.set_request_down(false);
    network.clear_requests();
    clear_logs();
    advance_steps(Duration::from_secs(6), Duration::from_millis(100)).await;
    println!(
        "OUTAGE_MEASURE scenario={scenario} recovery_readiness={:?}",
        running.worker.readiness()
    );
    print_logs(scenario);
    running.stop().await;
}

#[derive(Clone, Copy)]
enum TaskAction {
    Settle,
    Step,
    Mixed,
}

async fn measure_inflight_request_outage(action: TaskAction, count: usize) {
    let scenario = match (action, count) {
        (TaskAction::Settle, 1) => "request_down_one_settle",
        (TaskAction::Step, 1) => "request_down_one_step",
        (TaskAction::Mixed, 20) => "request_down_twenty_mixed",
        _ => "request_down_tasks",
    };
    let network = Arc::new(OutageNetwork::new());
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let mut registry = Registry::new();
    registry.register("child", |_ctx, _args| async { Ok(Value::default()) });
    registry.register("work", {
        let release = release.clone();
        move |ctx, _args| {
            let started_tx = started_tx.clone();
            let release = release.clone();
            async move {
                let id = ctx.corr_id().to_owned();
                started_tx.send(id.clone()).unwrap();
                release.notified().await;
                let step = matches!(action, TaskAction::Step)
                    || (matches!(action, TaskAction::Mixed)
                        && id.rsplit('-').next().unwrap().parse::<usize>().unwrap() % 2 == 0);
                if step {
                    ctx.step("child", Vec::new()).await?;
                }
                Ok(Value::default())
            }
        }
    });

    let promises = PromiseClient::new(Arc::new(Transport::new(network.clone(), GROUP)));
    for index in 0..count {
        let id = format!("task-{index}");
        promises
            .create(
                CreateOptions::new(&id, i64::MAX)
                    .tag(
                        "workflow:target",
                        format!("nats://{}", worker_subject(GROUP)),
                    )
                    .tag("workflow:fn", "work"),
            )
            .await
            .unwrap();
    }

    let mut running = start_healthy(network.clone(), registry, 1_000).await;
    for index in 0..count {
        deliver_when_ready(&network, execute_payload(&format!("task-{index}"), 0)).await;
    }
    for _ in 0..count {
        started_rx.recv().await.unwrap();
    }

    network.set_request_down(true);
    network.clear_requests();
    clear_logs();
    advance_steps(Duration::from_millis(1_100), Duration::from_millis(50)).await;
    release.notify_waiters();
    advance_steps(Duration::from_millis(250), Duration::from_millis(50)).await;

    print_request_counts(scenario, &network);
    print_spacings(scenario, &network, "task.heartbeat");
    print_logs(scenario);
    print_resources(scenario, &network);
    assert_eq!(
        log_count(Level::WARN, "a call failed on the server or the network"),
        0,
        "{:?}",
        logs()
    );
    running.stop().await;
}

async fn measure_delivery_outage() {
    let scenario = "delivery_down";
    let network = Arc::new(OutageNetwork::new());
    let mut running = start_healthy(network.clone(), Registry::new(), 1_000).await;
    network.clear_requests();
    clear_logs();

    network.drop_delivery();
    network.set_subscribe_fails(true);
    advance_steps(Duration::from_secs(2), Duration::from_millis(100)).await;
    print_request_counts(scenario, &network);
    print_logs(scenario);
    print_resources(scenario, &network);

    network.set_subscribe_fails(false);
    network.restore_delivery();
    network.clear_requests();
    clear_logs();
    advance_steps(Duration::from_secs(6), Duration::from_millis(100)).await;
    println!(
        "OUTAGE_MEASURE scenario={scenario} recovery_readiness={:?}",
        running.worker.readiness()
    );
    print_logs(scenario);
    running.stop().await;
}

async fn measure_caller_wait() {
    let scenario = "caller_wait_request_down";
    let network = Arc::new(OutageNetwork::new());
    let promises = PromiseClient::new(Arc::new(Transport::new(network.clone(), GROUP)));
    let (promise, handle) = promises
        .create(CreateOptions::new("waiting-run", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    network.set_request_down(true);
    network.clear_requests();
    clear_logs();

    let waiter = tokio::spawn(handle.await_result());
    for _ in 0..299 {
        advance_waiter(Duration::from_secs(1)).await;
    }
    let finished_before_deadline = waiter.is_finished();
    advance_waiter(Duration::from_secs(1)).await;
    let result = waiter.await.unwrap();
    println!(
        "OUTAGE_MEASURE scenario={scenario} result={result:?} finished_before_deadline={finished_before_deadline}"
    );
    print_request_counts(scenario, &network);
    print_spacings(scenario, &network, "promise.get");
    print_logs(scenario);
    print_resources(scenario, &network);
    assert!(
        network.request_count("promise.get") >= 70,
        "fixed poll backoff produced only {} polls",
        network.request_count("promise.get")
    );

    network.set_request_down(false);
    let state = promises.get(&promise.id).await.unwrap();
    println!(
        "OUTAGE_MEASURE scenario={scenario} run_state={}",
        state.state
    );
    promises
        .resolve(&promise.id, codec::encode(&"done").unwrap())
        .await
        .unwrap();
    let (_, later) = promises
        .create(CreateOptions::new("waiting-run", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    let value = later.await_result().await.unwrap();
    println!(
        "OUTAGE_MEASURE scenario={scenario} later_value={:?}",
        codec::decode::<String>(&value).unwrap()
    );
}

#[tokio::test(start_paused = true)]
async fn outage_traffic_measurements_stay_bounded() {
    let _serial = serial_test_guard();
    install_log_capture();
    let _spinner = keep_time_manual();
    measure_idle_request_outage().await;
    measure_inflight_request_outage(TaskAction::Settle, 1).await;
    measure_inflight_request_outage(TaskAction::Step, 1).await;
    measure_inflight_request_outage(TaskAction::Mixed, 20).await;
    measure_delivery_outage().await;
    measure_caller_wait().await;
}

#[tokio::test(start_paused = true)]
async fn idle_request_outage_is_jittered_and_logged_once() {
    let _serial = serial_test_guard();
    install_log_capture();
    let _spinner = keep_time_manual();
    let network = Arc::new(OutageNetwork::new());
    let mut running = start_healthy(network.clone(), Registry::new(), 1_000).await;

    network.set_request_down(true);
    network.clear_requests();
    clear_logs();
    advance_steps(Duration::from_secs(20), Duration::from_millis(100)).await;

    let spacings = network.spacings_ms("promise.get");
    assert!(
        spacings
            .iter()
            .all(|spacing| (1_000..=2_000).contains(spacing)),
        "{spacings:?}"
    );
    assert!(
        spacings.iter().copied().collect::<BTreeSet<_>>().len() >= 2,
        "{spacings:?}"
    );
    assert_eq!(
        log_count(Level::WARN, "request transport unavailable"),
        1,
        "{:?}",
        logs()
    );
    let start = logs()
        .into_iter()
        .find(|record| record.message.contains("request transport unavailable"))
        .unwrap();
    assert!(start.fields.contains("probe with bounded jitter"));
    assert!(start.fields.contains("connection_error"));
    assert!(!start.fields.contains("request transport down"));

    network.set_request_down(false);
    network.clear_requests();
    clear_logs();
    advance_steps(Duration::from_secs(2), Duration::from_millis(100)).await;
    running
        .wait_for(|readiness| readiness == WorkerReadiness::Healthy)
        .await;
    assert_eq!(
        log_count(Level::INFO, "request transport restored"),
        1,
        "{:?}",
        logs()
    );
    running.stop().await;
}

#[tokio::test(start_paused = true)]
async fn caller_wait_uses_the_whole_deadline_and_leaves_the_run_pending() {
    let _serial = serial_test_guard();
    install_log_capture();
    let _spinner = keep_time_manual();
    let network = Arc::new(OutageNetwork::new());
    let promises = PromiseClient::new(Arc::new(Transport::new(network.clone(), GROUP)));
    let (promise, handle) = promises
        .create(CreateOptions::new("waiting-run", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    network.set_request_down(true);

    let waiter = tokio::spawn(handle.await_result());
    for _ in 0..299 {
        advance_waiter(Duration::from_secs(1)).await;
    }
    assert!(!waiter.is_finished(), "wait ended before its deadline");
    advance_waiter(Duration::from_secs(1)).await;
    assert!(waiter.is_finished(), "wait did not reach its deadline");
    assert!(matches!(
        waiter.await.unwrap(),
        Err(ClientError::AwaitTimeout)
    ));
    assert_eq!(network.active_requests(), 0);
    assert_eq!(network.active_subscriptions(), 0);

    network.set_request_down(false);
    assert_eq!(promises.get(&promise.id).await.unwrap().state, "pending");
    promises
        .resolve(&promise.id, codec::encode(&"done").unwrap())
        .await
        .unwrap();
    let (_, later) = promises
        .create(CreateOptions::new("waiting-run", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    let value = later.await_result().await.unwrap();
    assert_eq!(
        codec::decode::<String>(&value).unwrap().as_deref(),
        Some("done")
    );
}

#[tokio::test(start_paused = true)]
async fn repeated_waits_reuse_one_listener_address() {
    let _serial = serial_test_guard();
    install_log_capture();
    let _spinner = keep_time_manual();
    let network = Arc::new(OutageNetwork::new());
    let promises = PromiseClient::new(Arc::new(Transport::new(network.clone(), GROUP)));
    promises
        .create(CreateOptions::new("shared-wait", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();

    for _ in 0..1_000 {
        let (_, handle) = promises
            .create(CreateOptions::new("shared-wait", i64::MAX).tag("workflow:external", "true"))
            .await
            .unwrap();
        let waiter = tokio::spawn(handle.await_result());
        advance_waiter(Duration::from_millis(1)).await;
        waiter.abort();
        let _ = waiter.await;
    }

    let addresses: BTreeSet<String> = network.listener_addresses().into_iter().collect();
    assert_eq!(addresses.len(), 1, "{addresses:?}");
    assert_eq!(network.active_subscriptions(), 0);
}

#[tokio::test(start_paused = true)]
async fn request_outage_start_summary_and_reset() {
    let _serial = serial_test_guard();
    install_log_capture();
    let _spinner = keep_time_manual();
    let network = Arc::new(OutageNetwork::new());
    let mut running = start_healthy(network.clone(), Registry::new(), 1_000).await;

    network.set_request_down(true);
    clear_logs();
    advance_steps(Duration::from_secs(3), Duration::from_millis(100)).await;
    network.set_request_down(false);
    advance_steps(Duration::from_secs(3), Duration::from_millis(100)).await;
    running
        .wait_for(|readiness| readiness == WorkerReadiness::Healthy)
        .await;

    let first_summaries: Vec<LogRecord> = logs()
        .into_iter()
        .filter(|record| {
            record.level == Level::INFO && record.message.contains("request transport restored")
        })
        .collect();
    assert_eq!(first_summaries.len(), 1, "{:?}", logs());
    assert!(failure_total(&first_summaries[0]) > 0);
    assert_eq!(
        log_count(Level::WARN, "request transport unavailable"),
        1,
        "{:?}",
        logs()
    );

    clear_logs();
    network.set_request_down(true);
    advance_steps(Duration::from_secs(3), Duration::from_millis(100)).await;
    network.set_request_down(false);
    advance_steps(Duration::from_secs(3), Duration::from_millis(100)).await;
    running
        .wait_for(|readiness| readiness == WorkerReadiness::Healthy)
        .await;

    let second_summaries: Vec<LogRecord> = logs()
        .into_iter()
        .filter(|record| {
            record.level == Level::INFO && record.message.contains("request transport restored")
        })
        .collect();
    assert_eq!(second_summaries.len(), 1, "{:?}", logs());
    let second_count = failure_total(&second_summaries[0]);
    assert!(second_count > 0 && second_count <= 3, "{second_count}");
    assert_eq!(
        log_count(Level::WARN, "request transport unavailable"),
        1,
        "{:?}",
        logs()
    );
    running.stop().await;
}

#[tokio::test(start_paused = true)]
async fn fulfill_503_retries_are_bounded_and_jittered() {
    let _serial = serial_test_guard();
    install_log_capture();
    let _spinner = keep_time_manual();
    let network = Arc::new(OutageNetwork::new());
    network.set_force_status(Some(503));
    let transport = Arc::new(Transport::new(network.clone(), GROUP));
    let task = tokio::spawn(async move {
        task_fulfill(&transport, "fulfill-503", 1, "resolved", Value::default()).await
    });

    for _ in 0..1_000 {
        if task.is_finished() {
            break;
        }
        advance_waiter(Duration::from_millis(10)).await;
    }
    let error = task.await.unwrap().unwrap_err();
    assert!(matches!(error, ClientError::ServerError { code: 503, .. }));
    assert_eq!(network.request_count("task.fulfill"), 6);

    let spacings = network.spacings_ms("task.fulfill");
    assert_eq!(spacings.len(), 5, "{spacings:?}");
    let ranges = [
        (100, 199),
        (200, 399),
        (400, 799),
        (800, 1_599),
        (1_600, 3_199),
    ];
    for (spacing, (lower, upper)) in spacings.iter().zip(ranges) {
        assert!(
            (lower - 10..=upper + 10).contains(spacing),
            "spacing {spacing} outside {lower}..={upper}"
        );
    }
    assert!(spacings.iter().collect::<BTreeSet<_>>().len() >= 2);
    assert!(
        spacings.iter().sum::<u128>() > 3_100,
        "fixed 503 backoff produced {spacings:?}"
    );
    println!(
        "OUTAGE_MEASURE scenario=fulfill_503 attempts={} spacings_ms={spacings:?}",
        spacings.len() + 1
    );
}

#[tokio::test(start_paused = true)]
async fn both_transports_down_log_once_and_recover_on_the_same_worker() {
    let _serial = serial_test_guard();
    install_log_capture();
    let _spinner = keep_time_manual();
    let network = Arc::new(OutageNetwork::new());
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let mut registry = Registry::new();
    registry.register("work", {
        let release = release.clone();
        move |ctx, _args| {
            let started_tx = started_tx.clone();
            let release = release.clone();
            async move {
                let id = ctx.corr_id().to_owned();
                if id == "recovery-run" {
                    return Ok(Value::default());
                }
                started_tx.send(id).unwrap();
                release.notified().await;
                Ok(Value::default())
            }
        }
    });

    let promises = PromiseClient::new(Arc::new(Transport::new(network.clone(), GROUP)));
    promises
        .create(
            CreateOptions::new("both-task", i64::MAX)
                .tag(
                    "workflow:target",
                    format!("nats://{}", worker_subject(GROUP)),
                )
                .tag("workflow:fn", "work"),
        )
        .await
        .unwrap();
    let mut running = start_healthy(network.clone(), registry, 1_000).await;
    deliver_when_ready(&network, execute_payload("both-task", 0)).await;
    started_rx.recv().await.unwrap();

    network.set_request_down(true);
    network.drop_delivery();
    network.set_subscribe_fails(true);
    clear_logs();
    advance_steps(Duration::from_secs(2), Duration::from_millis(100)).await;
    release.notify_waiters();
    advance_steps(Duration::from_millis(500), Duration::from_millis(100)).await;

    let warnings: Vec<LogRecord> = logs()
        .into_iter()
        .filter(|record| record.level == Level::WARN)
        .collect();
    assert_eq!(warnings.len(), 2, "{:?}", logs());
    assert_eq!(
        log_count(Level::WARN, "request transport unavailable"),
        1,
        "{:?}",
        logs()
    );
    assert_eq!(
        log_count(Level::WARN, "delivery transport unavailable"),
        1,
        "{:?}",
        logs()
    );
    assert_eq!(
        log_count(Level::ERROR, "task handling failed"),
        0,
        "{:?}",
        logs()
    );

    network.set_request_down(false);
    network.set_subscribe_fails(false);
    network.restore_delivery();
    advance_steps(Duration::from_secs(15), Duration::from_millis(100)).await;
    running
        .wait_for(|readiness| readiness == WorkerReadiness::Healthy)
        .await;

    let request_summaries: Vec<LogRecord> = logs()
        .into_iter()
        .filter(|record| {
            record.level == Level::INFO && record.message.contains("request transport restored")
        })
        .collect();
    assert_eq!(request_summaries.len(), 1, "{:?}", logs());
    assert!(request_summaries[0].fields.contains("task.heartbeat:"));
    assert!(request_summaries[0].fields.contains("task.fulfill:"));
    assert_eq!(
        log_count(Level::INFO, "delivery transport restored"),
        1,
        "{:?}",
        logs()
    );
    let delivery_summary = logs()
        .into_iter()
        .find(|record| record.message.contains("delivery transport restored"))
        .unwrap();
    assert!(delivery_summary.fields.contains("failures=none"));

    clear_logs();
    network.clear_requests();
    promises
        .create(
            CreateOptions::new("recovery-run", i64::MAX)
                .tag(
                    "workflow:target",
                    format!("nats://{}", worker_subject(GROUP)),
                )
                .tag("workflow:fn", "work"),
        )
        .await
        .unwrap();
    deliver_when_ready(&network, execute_payload("recovery-run", 0)).await;
    let mut state = String::new();
    for _ in 0..100 {
        advance(Duration::from_millis(100)).await;
        state = promises.get("recovery-run").await.unwrap().state;
        if state == "resolved" {
            break;
        }
    }
    assert_eq!(state, "resolved");
    assert_eq!(running.worker.readiness(), WorkerReadiness::Healthy);
    assert!(!running.task.as_ref().unwrap().is_finished());
    running.stop().await;
}

async fn wait_with_notification_failure(
    network: Arc<OutageNetwork>,
    id: &str,
    notification_down: bool,
    listener_registration_down: bool,
) {
    let promises = PromiseClient::new(Arc::new(Transport::new(network.clone(), GROUP)));
    let (promise, handle) = promises
        .create(CreateOptions::new(id, i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    network.set_notification_down(notification_down);
    network.set_listener_registration_down(listener_registration_down);

    let waiter = tokio::spawn(handle.await_result());
    advance_waiter(Duration::from_millis(20)).await;
    promises
        .resolve(&promise.id, codec::encode(&"done").unwrap())
        .await
        .unwrap();
    advance_waiter(Duration::from_millis(500)).await;
    let value = waiter.await.unwrap().unwrap();
    assert_eq!(
        codec::decode::<String>(&value).unwrap().as_deref(),
        Some("done")
    );
    assert_eq!(network.active_subscriptions(), 0);
}

#[tokio::test(start_paused = true)]
async fn caller_wait_returns_an_application_error_without_waiting_for_the_deadline() {
    let _serial = serial_test_guard();
    install_log_capture();
    let _spinner = keep_time_manual();
    let network = Arc::new(OutageNetwork::new());
    let promises = PromiseClient::new(Arc::new(Transport::new(network.clone(), GROUP)));
    let (_, handle) = promises
        .create(CreateOptions::new("wait-404", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    network.set_force_promise_get_status(Some(404));

    let waiter = tokio::spawn(handle.await_result());
    advance_waiter(Duration::from_millis(500)).await;
    assert!(waiter.is_finished(), "application error was retried");
    assert!(matches!(
        waiter.await.unwrap(),
        Err(ClientError::ServerError { code: 404, .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn caller_wait_with_only_the_notification_path_down_uses_polling() {
    let _serial = serial_test_guard();
    install_log_capture();
    let _spinner = keep_time_manual();
    let network = Arc::new(OutageNetwork::new());

    wait_with_notification_failure(network.clone(), "notify-subscribe-down", true, false).await;
    network.set_notification_down(false);
    wait_with_notification_failure(network.clone(), "notify-register-down", false, true).await;
}

#[test]
fn local_listener_registrations_are_bounded() {
    let _serial = serial_test_guard();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let network = Arc::new(LocalNetwork::new());
        let transport = Arc::new(Transport::new(network.clone(), "listener-bound"));
        let promises = PromiseClient::new(transport.clone());
        let (promise, _) = promises
            .create(CreateOptions::new("listener-bound", i64::MAX).tag("workflow:external", "true"))
            .await
            .unwrap();

        let mut subscription = transport.subscribe("_INBOX.fixed").await.unwrap();
        let deliveries = Arc::new(AtomicUsize::new(0));
        let receiver = tokio::spawn({
            let deliveries = deliveries.clone();
            async move {
                while subscription.next().await.is_some() {
                    deliveries.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        for _ in 0..1_000 {
            transport
                .send(
                    "promise.register_listener",
                    json!({"awaited": promise.id, "address": "_INBOX.fixed"}),
                )
                .await
                .unwrap();
            tokio::task::yield_now().await;
        }
        promises
            .resolve(&promise.id, Value::default())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let deliveries = deliveries.load(Ordering::SeqCst);
        println!("OUTAGE_MEASURE scenario=listener_dedupe deliveries={deliveries}");
        assert_eq!(deliveries, 1);
        receiver.abort();
        let _ = receiver.await;
    });
}

#[allow(dead_code)]
fn _unused_measurement_helpers(network: &OutageNetwork) {
    network.set_listener_registration_down(false);
    network.set_notification_down(false);
    let _ = network.request_count("promise.get");
    let _ = network.listener_addresses();
    let _ = PROBE_ID;
    let _ = WorkerTransport::Request;
    let _ = Client::local();
}
