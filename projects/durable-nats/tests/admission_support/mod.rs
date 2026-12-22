//! Shared harness for the live admission measurements.
//!
//! The workers speak the engine protocol directly over NATS. They do not use
//! any SDK, so the measurements describe admission in the engine and broker
//! rather than an SDK queue.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_nats::jetstream::consumer::PullConsumer;
use async_nats::jetstream::kv::Store;
use async_nats::HeaderMap;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::{ContainerAsync, GenericImage, ImageExt};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinHandle;
use trogon_nats::test_support::{published_port, start_tied};

pub const PARTITIONS: usize = 2;
pub const ENGINE_COUNT: usize = 1;
pub const RETRY_TTL_MS: i64 = 500;
pub const MAX_DELIVER: Option<i64> = None;
pub const SLOW_TASKS: usize = 30;
pub const SLOW_CONCURRENCY: usize = 4;
pub const SLOW_MS: u64 = 2_000;
pub const SLOW_LEASE_TTL_MS: i64 = 1_500;
pub const FLAKY_TASKS: usize = 30;
pub const FLAKY_CONCURRENCY: usize = 4;
pub const HEALTHY_CONCURRENCY: usize = 4;
pub const HEALTHY_BATCH: usize = 20;
pub const LEASE_TTL_MS: i64 = 4_000;
pub const PROBE_TTL_MS: i64 = 2_000;
pub const PROBE_DURATION: Duration = Duration::from_secs(6);
pub const PROBE_INTERVAL: Duration = Duration::from_millis(500);
pub const MEASURE_WINDOW: Duration = Duration::from_secs(10);
pub const EVENTUAL_BOUND: Duration = Duration::from_secs(30);
pub const REPETITIONS: usize = 2;
pub const SEED: u64 = 20_261_209;

pub const HEALTHY_SUBJECT: &str = "workers.admission.healthy";
pub const SLOW_SUBJECT: &str = "workers.admission.slow";
pub const FLAKY_SUBJECT: &str = "workers.admission.flaky";
pub const PROBE_SUBJECT: &str = "workers.admission.probe";

pub struct TestBroker {
    pub nats_url: String,
    pub nc: async_nats::Client,
    pub js: async_nats::jetstream::Context,
    pub kv: Store,
    shutdown: watch::Sender<bool>,
    server: Option<JoinHandle<()>>,
    _container: Option<ContainerAsync<GenericImage>>,
}

impl TestBroker {
    pub async fn connect(partitions: usize) -> anyhow::Result<Self> {
        let (nats_url, container) = if let Ok(url) = std::env::var("DURABLE_ADMISSION_NATS_URL") {
            (url, None)
        } else {
            let container = start_tied(|| {
                GenericImage::new("nats", "2.14.6")
                    .with_exposed_port(4222.tcp())
                    .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                    .with_cmd(["-js"])
            })
            .await?;
            let port = published_port(&container, 4222).await;
            (format!("nats://127.0.0.1:{port}"), Some(container))
        };
        let nc = {
            let __nats_address = &nats_url;
            trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
            async_nats::connect(__nats_address).await
        }?;
        let js = async_nats::jetstream::new(nc.clone());
        durable_nats::stream::ensure_stream(&js, partitions).await?;
        let kv = durable_nats::stream::ensure_kv(&js).await?;
        let (shutdown, _) = watch::channel(true);
        Ok(Self {
            nats_url,
            nc,
            js,
            kv,
            shutdown,
            server: None,
            _container: container,
        })
    }

    pub async fn start_engine(
        &mut self,
        partitions: usize,
        max_deliver: Option<i64>,
        retry_ttl: i64,
    ) -> anyhow::Result<()> {
        let (shutdown, shutdown_rx) = watch::channel(true);
        let (ready, started) = tokio::sync::oneshot::channel();
        let nc = self.nc.clone();
        let js = self.js.clone();
        let nats_url = self.nats_url.clone();
        let handle = tokio::spawn(async move {
            let result = durable_nats::server::serve_with_debug_flag_and_max_deliver(
                shutdown_rx,
                nc,
                js,
                nats_url,
                retry_ttl,
                partitions,
                vec![],
                false,
                durable_nats::debug::DebugMode::default(),
                Some(ready),
                max_deliver,
            )
            .await;
            if let Err(error) = result {
                eprintln!("admission test server stopped: {error}");
            }
        });
        tokio::time::timeout(Duration::from_secs(15), started)
            .await
            .map_err(|_| anyhow::anyhow!("engine did not report ready"))??;
        self.shutdown = shutdown;
        self.server = Some(handle);
        Ok(())
    }

    pub async fn stop(&mut self) -> anyhow::Result<()> {
        let _ = self.shutdown.send(false);
        if let Some(server) = self.server.take() {
            tokio::time::timeout(Duration::from_secs(10), server)
                .await
                .map_err(|_| anyhow::anyhow!("engine did not stop"))??;
        }
        Ok(())
    }
}

impl Drop for TestBroker {
    fn drop(&mut self) {
        let _ = self.shutdown.send(false);
        if let Some(server) = self.server.take() {
            server.abort();
        }
    }
}

pub fn envelope(origin: &str, kind: &str, data: Value) -> Value {
    json!({
        "kind": kind,
        "head": {
            "corrId": durable_nats::protocol::new_corr_id(),
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": origin,
        },
        "data": data,
    })
}

pub fn encoded(value: &Value) -> String {
    STANDARD.encode(serde_json::to_vec(value).expect("test value serializes"))
}

pub fn promise_create(
    origin: &str,
    id: &str,
    function: &str,
    target: &str,
    param: Value,
    timeout_at: i64,
) -> Value {
    envelope(
        origin,
        "promise.create",
        json!({
            "id": id,
            "timeoutAt": timeout_at,
            "param": {"data": encoded(&param)},
            "tags": {
                "workflow:fn": function,
                "workflow:target": target,
            },
        }),
    )
}

pub fn settle_action(id: &str, state: &str, value: Value) -> Value {
    json!({
        "kind": "promise.settle",
        "data": {
            "id": id,
            "state": state,
            "value": {"data": encoded(&value)},
        },
    })
}

pub struct RpcResponse {
    pub status: i64,
    pub body: Value,
    pub latency: Duration,
}

pub async fn rpc(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    data: Value,
    timeout: Duration,
) -> anyhow::Result<RpcResponse> {
    let inbox = nc.new_inbox();
    let mut replies = nc.subscribe(inbox.clone()).await?;
    let request = envelope(origin, kind, data);
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    let started = Instant::now();
    nc.publish_with_headers(
        durable_nats::stream::publish_subject(origin),
        headers,
        serde_json::to_vec(&request)?.into(),
    )
    .await?;
    nc.flush().await?;
    let message = tokio::time::timeout(timeout, replies.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for {kind} reply"))?
        .ok_or_else(|| anyhow::anyhow!("{kind} reply subscription closed"))?;
    let body: Value = serde_json::from_slice(&message.payload)?;
    let status = body["head"]["status"].as_i64().unwrap_or_default();
    Ok(RpcResponse {
        status,
        body,
        latency: started.elapsed(),
    })
}

pub async fn publish_request(
    js: &async_nats::jetstream::Context,
    origin: &str,
    request: &Value,
) -> anyhow::Result<u64> {
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", "workflow.internal.noreply");
    let ack = js
        .publish_with_headers(
            durable_nats::stream::publish_subject(origin),
            headers,
            serde_json::to_vec(request)?.into(),
        )
        .await?
        .await?;
    Ok(ack.sequence)
}

pub async fn publish_timed(
    js: &async_nats::jetstream::Context,
    origin: &str,
    request: &Value,
) -> anyhow::Result<Instant> {
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", "workflow.internal.noreply");
    let started = Instant::now();
    js.publish_with_headers(
        durable_nats::stream::publish_subject(origin),
        headers,
        serde_json::to_vec(request)?.into(),
    )
    .await?
    .await?;
    Ok(started)
}

pub fn origin_partition(origin: &str, partitions: usize) -> usize {
    let token = durable_nats::stream::publish_subject(origin);
    let token = token
        .strip_prefix("workflow.requests.")
        .expect("request subject prefix");
    let mut hash: u32 = 0x811c_9dc5;
    for byte in token.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    (hash % partitions as u32) as usize
}

pub fn origin_with_partition(prefix: &str, partitions: usize, wanted: usize) -> String {
    for index in 0..10_000usize {
        let candidate = format!("{prefix}-{index}");
        if origin_partition(&candidate, partitions) == wanted {
            return candidate;
        }
    }
    panic!("could not find origin for partition {wanted}");
}

pub async fn verify_partition(
    js: &async_nats::jetstream::Context,
    origin: &str,
    partitions: usize,
) -> anyhow::Result<()> {
    let sequence = publish_request(js, origin, &envelope(origin, "engine.info", json!({}))).await?;
    let response: Value = js
        .request(
            format!("STREAM.MSG.GET.{}", durable_nats::stream::STREAM_NAME),
            &json!({"seq": sequence}),
        )
        .await?;
    anyhow::ensure!(response.get("error").is_none(), "stream lookup: {response}");
    let subject = response["message"]["subject"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("stream message omitted subject"))?;
    let expected = format!(
        "{}.{}",
        durable_nats::stream::SUBJECT_PREFIX,
        origin_partition(origin, partitions)
    );
    anyhow::ensure!(
        subject == expected,
        "origin {origin} mapped to {subject}, expected {expected}"
    );
    let stream = js.get_stream(durable_nats::stream::STREAM_NAME).await?;
    stream.purge().await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Healthy,
    Slow,
    Flaky,
    Probe,
}

impl Role {
    pub fn subject(self) -> &'static str {
        match self {
            Role::Healthy => HEALTHY_SUBJECT,
            Role::Slow => SLOW_SUBJECT,
            Role::Flaky => FLAKY_SUBJECT,
            Role::Probe => PROBE_SUBJECT,
        }
    }

    fn pid(self) -> &'static str {
        match self {
            Role::Healthy => "admission-healthy-worker",
            Role::Slow => "admission-slow-worker",
            Role::Flaky => "admission-flaky-worker",
            Role::Probe => "admission-probe-worker",
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ProbeResult {
    pub started: bool,
    pub start_latency_ms: Option<f64>,
    pub acquire_ok: bool,
    pub heartbeat_attempts: usize,
    pub heartbeat_timeouts: usize,
    pub heartbeat_latency_ms: Vec<f64>,
    pub still_acquired_checks: usize,
    pub lease_lost: bool,
    pub lease_lost_after_ms: Option<f64>,
    pub settle_attempted: bool,
    pub settle_status: Option<i64>,
    pub settle_latency_ms: Option<f64>,
    pub settle_ok: bool,
}

#[derive(Debug, Default)]
pub struct WorkerMetrics {
    pub first_execute: HashMap<String, Instant>,
    pub completed_at: HashMap<String, Instant>,
    pub attempts: Vec<Instant>,
    pub slow_completed: Vec<Instant>,
    pub slow_settle_failures: usize,
    pub heartbeat_latency_ms: Vec<f64>,
    pub probe: Option<ProbeResult>,
    pub errors: Vec<String>,
}

pub struct WorkerHandle {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    pub metrics: Arc<Mutex<WorkerMetrics>>,
}

impl WorkerHandle {
    pub async fn shutdown(self) {
        let _ = self.stop.send(false);
        let _ = tokio::time::timeout(Duration::from_secs(5), self.task).await;
    }
}

async fn confirm_subscribed(nc: &async_nats::Client) -> anyhow::Result<()> {
    let inbox = nc.new_inbox();
    let mut echoed = nc.subscribe(inbox.clone()).await?;
    nc.publish(inbox, Vec::new().into()).await?;
    tokio::time::timeout(Duration::from_secs(10), echoed.next())
        .await
        .map_err(|_| anyhow::anyhow!("the server did not confirm the worker subscription"))?
        .ok_or_else(|| anyhow::anyhow!("the subscription confirmation closed"))?;
    Ok(())
}

pub async fn spawn_worker(
    nc: &async_nats::Client,
    origin: &str,
    role: Role,
    concurrency: usize,
) -> anyhow::Result<WorkerHandle> {
    let mut subscription = nc.subscribe(role.subject()).await?;
    // The engine publishes execute messages from another connection; wait until the server has registered this
    // subscription so no message published before the worker is ready is lost.
    confirm_subscribed(nc).await?;
    let (stop, mut stop_rx) = watch::channel(true);
    let metrics = Arc::new(Mutex::new(WorkerMetrics::default()));
    let worker_metrics = Arc::clone(&metrics);
    let nc = nc.clone();
    let origin = origin.to_owned();
    let task = tokio::spawn(async move {
        let semaphore = Arc::new(Semaphore::new(concurrency));
        let in_flight = Arc::new(Mutex::new(HashSet::<(String, i32)>::new()));
        loop {
            tokio::select! {
                changed = stop_rx.changed() => {
                    if changed.is_err() || !*stop_rx.borrow() {
                        break;
                    }
                }
                message = subscription.next() => {
                    let Some(message) = message else { break };
                    let Ok(execute) = serde_json::from_slice::<Value>(&message.payload) else {
                        continue;
                    };
                    if execute["kind"] != "execute" {
                        continue;
                    }
                    let Some(id) = execute["data"]["task"]["id"].as_str().map(str::to_owned) else {
                        continue;
                    };
                    let version = execute["data"]["task"]["version"]
                        .as_i64()
                        .unwrap_or_default() as i32;
                    if !in_flight.lock().expect("in-flight lock").insert((id.clone(), version)) {
                        continue;
                    }
                    worker_metrics
                        .lock()
                        .expect("metrics lock")
                        .first_execute
                        .entry(id.clone())
                        .or_insert_with(Instant::now);
                    let permit = Arc::clone(&semaphore);
                    let handler_metrics = Arc::clone(&worker_metrics);
                    let handler_in_flight = Arc::clone(&in_flight);
                    let handler_nc = nc.clone();
                    let handler_origin = origin.clone();
                    tokio::spawn(async move {
                        let _permit = permit
                            .acquire_owned()
                            .await
                            .expect("admission semaphore is open");
                        match role {
                            Role::Healthy => {
                                run_healthy(&handler_nc, &handler_metrics, &handler_origin, &id, version).await;
                            }
                            Role::Slow => {
                                run_slow(&handler_nc, &handler_metrics, &handler_origin, &id, version).await;
                            }
                            Role::Flaky => {
                                run_flaky(&handler_nc, &handler_metrics, &handler_origin, &id, version).await;
                            }
                            Role::Probe => {
                                run_probe(&handler_nc, &handler_metrics, &handler_origin, &id, version).await;
                            }
                        }
                        handler_in_flight
                            .lock()
                            .expect("in-flight lock")
                            .remove(&(id, version));
                    });
                }
            }
        }
    });
    Ok(WorkerHandle {
        stop,
        task,
        metrics,
    })
}

async fn run_healthy(
    nc: &async_nats::Client,
    metrics: &Arc<Mutex<WorkerMetrics>>,
    origin: &str,
    id: &str,
    version: i32,
) {
    let acquired = match rpc(
        nc,
        origin,
        "task.acquire",
        json!({
            "id": id,
            "version": version,
            "pid": Role::Healthy.pid(),
            "ttl": LEASE_TTL_MS,
        }),
        Duration::from_secs(3),
    )
    .await
    {
        Ok(response) if response.status == 200 => response,
        Ok(response) => {
            record_error(
                metrics,
                format!("healthy acquire status {}", response.status),
            );
            return;
        }
        Err(error) => {
            record_error(metrics, format!("healthy acquire: {error}"));
            return;
        }
    };
    let acquired_version = acquired.body["data"]["task"]["version"]
        .as_i64()
        .unwrap_or_default() as i32;
    let action = settle_action(id, "resolved", json!({"ok": true}));
    match rpc(
        nc,
        origin,
        "task.fulfill",
        json!({
            "id": id,
            "version": acquired_version,
            "action": action,
        }),
        Duration::from_secs(3),
    )
    .await
    {
        Ok(response) if response.status == 200 => {
            metrics
                .lock()
                .expect("metrics lock")
                .completed_at
                .insert(id.to_owned(), Instant::now());
        }
        Ok(response) => {
            record_error(
                metrics,
                format!("healthy fulfill status {}", response.status),
            );
        }
        Err(error) => record_error(metrics, format!("healthy fulfill: {error}")),
    }
}

async fn run_slow(
    nc: &async_nats::Client,
    metrics: &Arc<Mutex<WorkerMetrics>>,
    origin: &str,
    id: &str,
    version: i32,
) {
    let acquired = match rpc(
        nc,
        origin,
        "task.acquire",
        json!({
            "id": id,
            "version": version,
            "pid": Role::Slow.pid(),
            "ttl": SLOW_LEASE_TTL_MS,
        }),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(response) if response.status == 200 => response,
        Ok(response) => {
            record_error(metrics, format!("slow acquire status {}", response.status));
            return;
        }
        Err(error) => {
            record_error(metrics, format!("slow acquire: {error}"));
            return;
        }
    };
    let acquired_version = acquired.body["data"]["task"]["version"]
        .as_i64()
        .unwrap_or_default() as i32;
    let stop = Arc::new(AtomicBool::new(false));
    let heartbeat_stop = Arc::clone(&stop);
    let heartbeat_nc = nc.clone();
    let heartbeat_metrics = Arc::clone(metrics);
    let heartbeat_origin = origin.to_owned();
    let heartbeat_id = id.to_owned();
    let heartbeat = tokio::spawn(async move {
        let interval = Duration::from_millis((SLOW_LEASE_TTL_MS as u64 / 2).max(500));
        loop {
            tokio::time::sleep(interval).await;
            if heartbeat_stop.load(Ordering::SeqCst) {
                break;
            }
            let started = Instant::now();
            let result = rpc(
                &heartbeat_nc,
                &heartbeat_origin,
                "task.heartbeat",
                json!({
                    "pid": Role::Slow.pid(),
                    "tasks": [{"id": heartbeat_id, "version": acquired_version}],
                }),
                Duration::from_secs(2),
            )
            .await;
            if result.is_ok() {
                heartbeat_metrics
                    .lock()
                    .expect("metrics lock")
                    .heartbeat_latency_ms
                    .push(started.elapsed().as_secs_f64() * 1000.0);
            }
        }
    });
    let jitter = seeded_jitter(id, SLOW_MS / 5);
    tokio::time::sleep(Duration::from_millis(SLOW_MS - SLOW_MS / 5 + jitter)).await;
    stop.store(true, Ordering::SeqCst);
    let _ = heartbeat.await;
    let action = settle_action(id, "resolved", json!({"slow": true}));
    match rpc(
        nc,
        origin,
        "task.fulfill",
        json!({
            "id": id,
            "version": acquired_version,
            "action": action,
        }),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(response) if response.status == 200 => {
            metrics
                .lock()
                .expect("metrics lock")
                .slow_completed
                .push(Instant::now());
        }
        Ok(response) => {
            let mut metrics = metrics.lock().expect("metrics lock");
            metrics.slow_settle_failures += 1;
            metrics
                .errors
                .push(format!("slow fulfill status {}", response.status));
        }
        Err(error) => {
            let mut metrics = metrics.lock().expect("metrics lock");
            metrics.slow_settle_failures += 1;
            metrics.errors.push(format!("slow fulfill: {error}"));
        }
    }
}

async fn run_flaky(
    nc: &async_nats::Client,
    metrics: &Arc<Mutex<WorkerMetrics>>,
    origin: &str,
    id: &str,
    version: i32,
) {
    let acquired = match rpc(
        nc,
        origin,
        "task.acquire",
        json!({
            "id": id,
            "version": version,
            "pid": Role::Flaky.pid(),
            "ttl": LEASE_TTL_MS,
        }),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(response) if response.status == 200 => response,
        Ok(response) => {
            record_error(metrics, format!("flaky acquire status {}", response.status));
            return;
        }
        Err(error) => {
            record_error(metrics, format!("flaky acquire: {error}"));
            return;
        }
    };
    let acquired_version = acquired.body["data"]["task"]["version"]
        .as_i64()
        .unwrap_or_default() as i32;
    metrics
        .lock()
        .expect("metrics lock")
        .attempts
        .push(Instant::now());
    if let Err(error) = rpc(
        nc,
        origin,
        "task.release",
        json!({"id": id, "version": acquired_version}),
        Duration::from_secs(5),
    )
    .await
    {
        record_error(metrics, format!("flaky release: {error}"));
    }
}

async fn run_probe(
    nc: &async_nats::Client,
    metrics: &Arc<Mutex<WorkerMetrics>>,
    origin: &str,
    id: &str,
    version: i32,
) {
    let mut probe = ProbeResult {
        started: true,
        start_latency_ms: None,
        ..ProbeResult::default()
    };
    let acquired = match rpc(
        nc,
        origin,
        "task.acquire",
        json!({
            "id": id,
            "version": version,
            "pid": Role::Probe.pid(),
            "ttl": PROBE_TTL_MS,
        }),
        Duration::from_secs(3),
    )
    .await
    {
        Ok(response) if response.status == 200 => response,
        Ok(response) => {
            record_error(metrics, format!("probe acquire status {}", response.status));
            metrics.lock().expect("metrics lock").probe = Some(probe);
            return;
        }
        Err(error) => {
            record_error(metrics, format!("probe acquire: {error}"));
            metrics.lock().expect("metrics lock").probe = Some(probe);
            return;
        }
    };
    probe.acquire_ok = true;
    let acquired_version = acquired.body["data"]["task"]["version"]
        .as_i64()
        .unwrap_or_default() as i32;
    let started = Instant::now();
    while started.elapsed() < PROBE_DURATION {
        tokio::time::sleep(PROBE_INTERVAL).await;
        probe.heartbeat_attempts += 1;
        let heartbeat_started = Instant::now();
        match rpc(
            nc,
            origin,
            "task.heartbeat",
            json!({
                "pid": Role::Probe.pid(),
                "tasks": [{"id": id, "version": acquired_version}],
            }),
            Duration::from_secs(1),
        )
        .await
        {
            Ok(response) => {
                probe
                    .heartbeat_latency_ms
                    .push(heartbeat_started.elapsed().as_secs_f64() * 1000.0);
                if response.status != 200 {
                    record_error(
                        metrics,
                        format!("probe heartbeat status {}", response.status),
                    );
                }
            }
            Err(_) => probe.heartbeat_timeouts += 1,
        }
        if let Ok(response) = rpc(
            nc,
            origin,
            "task.get",
            json!({"id": id}),
            Duration::from_secs(1),
        )
        .await
        {
            let task = &response.body["data"]["task"];
            let acquired = task["state"] == "acquired"
                && task["pid"].as_str() == Some(Role::Probe.pid())
                && task["version"].as_i64() == Some(i64::from(acquired_version));
            if acquired {
                probe.still_acquired_checks += 1;
            } else {
                probe.lease_lost = true;
                probe.lease_lost_after_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                break;
            }
        }
    }
    probe.settle_attempted = true;
    let action = settle_action(id, "resolved", json!({"probe": true}));
    let settle_started = Instant::now();
    match rpc(
        nc,
        origin,
        "task.fulfill",
        json!({
            "id": id,
            "version": acquired_version,
            "action": action,
        }),
        Duration::from_secs(3),
    )
    .await
    {
        Ok(response) => {
            probe.settle_status = Some(response.status);
            probe.settle_latency_ms = Some(settle_started.elapsed().as_secs_f64() * 1000.0);
            probe.settle_ok = response.status == 200;
        }
        Err(_) => probe.settle_latency_ms = Some(settle_started.elapsed().as_secs_f64() * 1000.0),
    }
    metrics.lock().expect("metrics lock").probe = Some(probe);
}

fn record_error(metrics: &Arc<Mutex<WorkerMetrics>>, error: String) {
    metrics.lock().expect("metrics lock").errors.push(error);
}

fn seeded_jitter(id: &str, range: u64) -> u64 {
    if range == 0 {
        return 0;
    }
    let mut hash = SEED;
    for byte in id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash % (range + 1)
}

#[derive(Debug, Clone, Serialize)]
pub struct ConsumerSample {
    pub elapsed_ms: u64,
    pub partition: usize,
    pub num_pending: u64,
    pub num_ack_pending: usize,
    pub num_redelivered: usize,
}

pub struct SamplerHandle {
    stop: watch::Sender<bool>,
    task: JoinHandle<Vec<ConsumerSample>>,
}

impl SamplerHandle {
    pub async fn stop(self) -> Vec<ConsumerSample> {
        let _ = self.stop.send(false);
        self.task.await.unwrap_or_default()
    }
}

pub fn spawn_sampler(js: &async_nats::jetstream::Context, partitions: usize) -> SamplerHandle {
    let (stop, mut stop_rx) = watch::channel(true);
    let js = js.clone();
    let task = tokio::spawn(async move {
        let started = Instant::now();
        let mut samples = Vec::new();
        loop {
            tokio::select! {
                changed = stop_rx.changed() => {
                    if changed.is_err() || !*stop_rx.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(250)) => {
                    for partition in 0..partitions {
                        let name = format!("workflow-consumer-{partition}");
                        let consumer: anyhow::Result<PullConsumer> = js
                            .get_consumer_from_stream(name, durable_nats::stream::STREAM_NAME)
                            .await
                            .map_err(anyhow::Error::from);
                        if let Ok(mut consumer) = consumer {
                            if let Ok(info) = consumer.info().await {
                                samples.push(ConsumerSample {
                                    elapsed_ms: started.elapsed().as_millis() as u64,
                                    partition,
                                    num_pending: info.num_pending,
                                    num_ack_pending: info.num_ack_pending,
                                    num_redelivered: info.num_redelivered,
                                });
                            }
                        }
                    }
                }
            }
        }
        samples
    });
    SamplerHandle { stop, task }
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub count: usize,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

pub fn summarize(values: &[f64]) -> Summary {
    if values.is_empty() {
        return Summary {
            count: 0,
            mean: 0.0,
            p50: 0.0,
            p95: 0.0,
            p99: 0.0,
            max: 0.0,
        };
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let percentile = |p: f64| {
        let rank = (p / 100.0 * (sorted.len() - 1) as f64).round() as usize;
        round3(sorted[rank.min(sorted.len() - 1)])
    };
    Summary {
        count: sorted.len(),
        mean: round3(sorted.iter().sum::<f64>() / sorted.len() as f64),
        p50: percentile(50.0),
        p95: percentile(95.0),
        p99: percentile(99.0),
        max: round3(*sorted.last().unwrap_or(&0.0)),
    }
}

pub fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

pub fn results_path() -> Option<PathBuf> {
    let setting = std::env::var("DURABLE_ADMISSION_RESULTS").ok()?;
    let path = if setting == "1" || setting.is_empty() {
        PathBuf::from("conformance/admission/results.json")
    } else {
        PathBuf::from(setting)
    };
    if path.is_absolute() {
        Some(path)
    } else {
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path))
    }
}

pub fn record_scenario(name: &str, value: Value) -> anyhow::Result<()> {
    let Some(path) = results_path() else {
        return Ok(());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut root = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| json!({"scenarios": {}}));
    if root.get("scenarios").is_none() {
        root = json!({"scenarios": {}});
    }
    root["seed"] = json!(SEED);
    root["parameters"] = workload_parameters();
    root["scenarios"][name] = value;
    std::fs::write(&path, serde_json::to_vec_pretty(&root)?)?;
    Ok(())
}

pub fn workload_parameters() -> Value {
    json!({
        "engineCount": ENGINE_COUNT,
        "partitions": PARTITIONS,
        "retryTtlMs": RETRY_TTL_MS,
        "maxDeliver": MAX_DELIVER,
        "workerCount": 4,
        "workers": {
            "healthy": {"concurrency": HEALTHY_CONCURRENCY},
            "slow": {"concurrency": SLOW_CONCURRENCY, "tasks": SLOW_TASKS, "slowMs": SLOW_MS, "leaseTtlMs": SLOW_LEASE_TTL_MS},
            "flaky": {"concurrency": FLAKY_CONCURRENCY, "tasks": FLAKY_TASKS},
            "probe": {"concurrency": 1, "ttlMs": PROBE_TTL_MS},
        },
        "healthyBatch": HEALTHY_BATCH,
        "leaseTtlMs": LEASE_TTL_MS,
        "probeDurationMs": PROBE_DURATION.as_millis(),
        "measureWindowMs": MEASURE_WINDOW.as_millis(),
        "eventualBoundMs": EVENTUAL_BOUND.as_millis(),
        "repetitions": REPETITIONS,
        "seed": SEED,
    })
}
