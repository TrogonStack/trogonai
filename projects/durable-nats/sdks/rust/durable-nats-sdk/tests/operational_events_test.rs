//! Worker operational events: exact event sequences and observer isolation.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::durable::ParamHeaders;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::events::{
    HandlerOutcome, OwnershipLossReason, WorkerEventObserver, WorkerEventStats,
    WorkerOperationalEvent,
};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{Network, NetworkConnectionState, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::{Value, VERSION};
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};
use futures::Stream;
use serde_json::{json, Value as Json};
use tokio::sync::{mpsc, Notify};
use tokio_stream::wrappers::UnboundedReceiverStream;

const GROUP: &str = "events";

#[test]
fn client_observer_option_defaults_to_no_stats() {
    let client = durable_nats_sdk::client::Client::local()
        .with_operational_events(|_: &WorkerOperationalEvent| {});
    assert_eq!(
        client.operational_event_stats(),
        WorkerEventStats::default()
    );
}

#[derive(Clone, Default)]
struct Collector {
    events: Arc<Mutex<Vec<WorkerOperationalEvent>>>,
}

impl Collector {
    fn snapshot(&self) -> Vec<WorkerOperationalEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl WorkerEventObserver for Collector {
    fn on_event(&self, event: &WorkerOperationalEvent) {
        self.events.lock().unwrap().push(*event);
    }
}

#[derive(Clone)]
struct TestNetwork {
    inner: Arc<LocalNetwork>,
    delivery_tx: Arc<Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>>,
    requests: Arc<Mutex<Vec<String>>>,
    scripted_status: Arc<Mutex<Option<(String, i32)>>>,
}

impl TestNetwork {
    fn new() -> Self {
        Self {
            inner: Arc::new(LocalNetwork::new()),
            delivery_tx: Arc::new(Mutex::new(None)),
            requests: Arc::new(Mutex::new(Vec::new())),
            scripted_status: Arc::new(Mutex::new(None)),
        }
    }

    fn set_status(&self, kind: &str, status: i32) {
        *self.scripted_status.lock().unwrap() = Some((kind.to_owned(), status));
    }

    fn set_fulfill_status(&self, status: i32) {
        self.set_status("task.fulfill", status);
    }

    fn deliver(&self, payload: Vec<u8>) -> bool {
        self.delivery_tx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|tx| tx.send(payload).is_ok())
    }

    async fn deliver_when_ready(&self, payload: Vec<u8>) {
        for _ in 0..100_000 {
            if self.deliver(payload.clone()) {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("delivery subscription did not become ready");
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn request_count(&self, kind: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| {
                serde_json::from_str::<Json>(request)
                    .ok()
                    .and_then(|value| value["kind"].as_str().map(|actual| actual == kind))
                    .unwrap_or(false)
            })
            .count()
    }

    fn record(&self, request: &str) {
        let mut value: Json = serde_json::from_str(request).unwrap();
        normalize_request(&mut value);
        self.requests
            .lock()
            .unwrap()
            .push(serde_json::to_string(&value).unwrap());
    }

    fn scripted_response(&self, request: &str) -> Option<String> {
        let (kind, status) = self.scripted_status.lock().unwrap().clone()?;
        let value: Json = serde_json::from_str(request).ok()?;
        if value["kind"] != kind.as_str() {
            return None;
        }
        let corr_id = value["head"]["corrId"].as_str().unwrap_or("").to_owned();
        Some(
            serde_json::to_string(&json!({
                "kind": kind,
                "head": { "corrId": corr_id, "status": status, "version": VERSION },
                "data": { "message": "scripted" },
            }))
            .unwrap(),
        )
    }
}

fn normalize_request(value: &mut Json) {
    match value {
        Json::Object(map) => {
            for (key, value) in map.iter_mut() {
                match key.as_str() {
                    "corrId" => *value = json!(""),
                    "address" => *value = json!("_INBOX"),
                    _ => normalize_request(value),
                }
            }
        }
        Json::Array(values) => {
            for value in values {
                normalize_request(value);
            }
        }
        _ => {}
    }
}

#[async_trait]
impl Network for TestNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        self.record(&request_json);
        if let Some(response) = self.scripted_response(&request_json) {
            return Ok(response);
        }
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        if subject != durable_nats_sdk::network::worker_subject(GROUP) {
            return self.inner.subscribe(subject).await;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        *self.delivery_tx.lock().unwrap() = Some(tx);
        Ok(Box::pin(UnboundedReceiverStream::new(rx)))
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        NetworkConnectionState::Connected
    }
}

struct RunningWorker {
    network: Arc<TestNetwork>,
    transport: Arc<Transport>,
    worker: Arc<Worker>,
    shutdown: Arc<Notify>,
    task: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl RunningWorker {
    async fn start(
        registry: Registry,
        network: Arc<TestNetwork>,
        observer: Option<Arc<dyn WorkerEventObserver>>,
    ) -> Self {
        Self::start_with_ttl(registry, network, observer, 3_600_000).await
    }

    async fn start_with_ttl(
        registry: Registry,
        network: Arc<TestNetwork>,
        observer: Option<Arc<dyn WorkerEventObserver>>,
        ttl: i64,
    ) -> Self {
        let transport = Arc::new(Transport::new(network.clone(), GROUP));
        let config = WorkerConfig::new("nats://unused", GROUP, "events-worker", ttl);
        let mut worker = Worker::new(
            config,
            registry,
            transport.clone(),
            Arc::new(DependencyMap::new()),
        )
        .with_delivery_network(network.clone());
        if let Some(observer) = observer {
            worker = worker.with_operational_events(observer);
        }
        let worker = Arc::new(worker);
        let shutdown = Arc::new(Notify::new());
        let task_worker = worker.clone();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            task_worker
                .start_until(async move { task_shutdown.notified().await })
                .await
        });
        Self {
            network,
            transport,
            worker,
            shutdown,
            task: Some(task),
        }
    }

    async fn stop(&mut self) -> anyhow::Result<()> {
        self.shutdown.notify_one();
        let task = self.task.take().expect("worker task");
        Ok(tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("worker shutdown exceeded its bound")??)
    }

    fn stats(&self) -> WorkerEventStats {
        self.worker.operational_event_stats()
    }
}

fn execute_payload(id: &str, version: i32) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "kind": "execute",
        "data": { "task": { "id": id, "version": version } }
    }))
    .unwrap()
}

async fn create_root(transport: &Arc<Transport>, id: &str, function: &str) {
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new(id, i64::MAX)
                .tag("workflow:target", format!("nats://workers.{GROUP}"))
                .tag("workflow:fn", function),
        )
        .await
        .expect("create root");
}

async fn task_state(transport: &Arc<Transport>, id: &str) -> Option<(String, i32)> {
    let response = transport.send("task.get", json!({ "id": id })).await.ok()?;
    let task = response.data.get("task")?;
    Some((
        task["state"].as_str()?.to_owned(),
        task["version"].as_i64()? as i32,
    ))
}

async fn wait_for_state(transport: &Arc<Transport>, id: &str, state: &str) -> i32 {
    for _ in 0..100_000 {
        if let Some((current, version)) = task_state(transport, id).await {
            if current == state {
                return version;
            }
        }
        tokio::task::yield_now().await;
    }
    panic!("task {id} did not reach state {state}");
}

async fn wait_until(mut predicate: impl FnMut() -> bool) {
    for _ in 0..100_000 {
        if predicate() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("condition not met");
}

fn text(value: impl serde::Serialize) -> Value {
    codec::encode(&value).unwrap()
}

fn no_retry() -> durable_nats_sdk::worker::RegistrationOptions {
    durable_nats_sdk::worker::RegistrationOptions::new().retry_policy(RetryPolicy::no_retry())
}

#[tokio::test(start_paused = true)]
async fn wait_latency_event_sequence_end_to_end() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    let collector = Collector::default();
    let mut registry = Registry::new();
    registry.register("step", |_ctx, _args| async move { Ok(text(41)) });
    registry.register("workflow", |ctx, _args| async move {
        let step: i64 = codec::decode(&ctx.step("step", vec![]).await?)?.unwrap_or(0);
        let decision: i64 = codec::decode(&ctx.external("wait-1").await?)?.unwrap_or(0);
        Ok(text(step + decision))
    });

    let mut worker =
        RunningWorker::start(registry, network.clone(), Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "order-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("order-1", 0))
        .await;
    let version = wait_for_state(&worker.transport, "order-1", "suspended").await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Suspended,
            })
    })
    .await;

    tokio::time::advance(Duration::from_millis(1500)).await;
    PromiseClient::new(worker.transport.clone())
        .resolve("wait-1", text(1))
        .await?;
    worker
        .network
        .deliver_when_ready(execute_payload("order-1", version))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Completed,
            })
    })
    .await;

    assert_eq!(
        collector.snapshot(),
        vec![
            WorkerOperationalEvent::HandlerAdmitted,
            WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Suspended,
            },
            WorkerOperationalEvent::HandlerAdmitted,
            WorkerOperationalEvent::WaitLatency { wait_ms: 1500 },
            WorkerOperationalEvent::ReplayPerformed {
                replayed_steps: 1,
                matched: true,
            },
            WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Completed,
            },
        ]
    );
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn handler_failed_event() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    let collector = Collector::default();
    let mut registry = Registry::new();
    registry.register_with_options(
        "workflow",
        |_ctx, _args| async move { Err(ClientError::Terminal("stop".to_owned())) },
        no_retry(),
    );
    let mut worker =
        RunningWorker::start(registry, network, Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "failed-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("failed-1", 0))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Failed,
            })
    })
    .await;
    assert_eq!(
        collector.snapshot(),
        vec![
            WorkerOperationalEvent::HandlerAdmitted,
            WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Failed,
            },
        ]
    );
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn handler_released_event() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    let collector = Collector::default();
    let mut registry = Registry::new();
    registry.register_with_options(
        "workflow",
        |_ctx, _args| async move { Err(ClientError::Rejected("retry".to_owned())) },
        durable_nats_sdk::worker::RegistrationOptions::new().retry_policy(RetryPolicy {
            max_attempts: 2,
            base_delay_ms: 0,
            max_delay_ms: 0,
            multiplier: 1.0,
            policy_id: None,
        }),
    );
    let mut worker =
        RunningWorker::start(registry, network, Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "released-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("released-1", 0))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Released,
            })
    })
    .await;
    assert_eq!(
        collector.snapshot(),
        vec![
            WorkerOperationalEvent::HandlerAdmitted,
            WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Released,
            },
        ]
    );
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn handler_lost_ownership_event() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    network.set_fulfill_status(409);
    let collector = Collector::default();
    let mut registry = Registry::new();
    registry.register("workflow", |_ctx, _args| async move { Ok(text("done")) });
    let mut worker =
        RunningWorker::start(registry, network, Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "lost-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("lost-1", 0))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::LostOwnership,
            })
    })
    .await;
    assert_eq!(
        collector.snapshot(),
        vec![
            WorkerOperationalEvent::HandlerAdmitted,
            WorkerOperationalEvent::OwnershipLost {
                reason: OwnershipLossReason::LeaseConflict,
            },
            WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::LostOwnership,
            },
        ]
    );
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn acquire_conflict_emits_no_events() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    let collector = Collector::default();
    let mut registry = Registry::new();
    registry.register("workflow", |_ctx, _args| async move { Ok(text("done")) });
    let mut worker =
        RunningWorker::start(registry, network, Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "conflict-1", "workflow").await;
    durable_nats_sdk::promises::task_acquire(
        &worker.transport,
        "conflict-1",
        0,
        "other-worker",
        30_000,
    )
    .await?;
    worker
        .network
        .deliver_when_ready(execute_payload("conflict-1", 0))
        .await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert!(collector.snapshot().is_empty());
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn handler_abandoned_event() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    network.set_fulfill_status(599);
    let collector = Collector::default();
    let mut registry = Registry::new();
    registry.register("workflow", |_ctx, _args| async move { Ok(text("done")) });
    let mut worker =
        RunningWorker::start(registry, network, Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "abandoned-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("abandoned-1", 0))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Abandoned,
            })
    })
    .await;
    assert_eq!(
        collector.snapshot(),
        vec![
            WorkerOperationalEvent::HandlerAdmitted,
            WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Abandoned,
            },
        ]
    );
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn replay_divergence_emits_replay_event() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    let collector = Collector::default();
    let changed = Arc::new(AtomicBool::new(false));
    let mut registry = Registry::new();
    registry.register("a", |_ctx, _args| async move { Ok(text("a")) });
    registry.register("b", |_ctx, _args| async move { Ok(text("b")) });
    let handler_changed = changed.clone();
    registry.register("workflow", move |ctx, _args| {
        let changed = handler_changed.clone();
        async move {
            if changed.load(Ordering::SeqCst) {
                ctx.step("b", vec![]).await?;
            } else {
                ctx.step("a", vec![]).await?;
            }
            ctx.external("wait-1").await?;
            Ok(text("done"))
        }
    });
    let mut worker =
        RunningWorker::start(registry, network, Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "diverge-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("diverge-1", 0))
        .await;
    let version = wait_for_state(&worker.transport, "diverge-1", "suspended").await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Suspended,
            })
    })
    .await;

    changed.store(true, Ordering::SeqCst);
    PromiseClient::new(worker.transport.clone())
        .resolve("wait-1", text(1))
        .await?;
    worker
        .network
        .deliver_when_ready(execute_payload("diverge-1", version))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Released,
            })
    })
    .await;

    assert!(collector
        .snapshot()
        .contains(&WorkerOperationalEvent::ReplayPerformed {
            replayed_steps: 0,
            matched: false,
        }));
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn replay_counts_recorded_effects() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    let collector = Collector::default();
    let mut registry = Registry::new();
    registry.register("workflow", |ctx, _args| async move {
        ctx.now().await?;
        ctx.random().await?;
        ctx.uuid().await?;
        ctx.flush(&ParamHeaders::new()).await?;
        ctx.detached("child", vec![]).await?;
        ctx.sleep(Duration::from_secs(3600)).await?;
        Ok(text("done"))
    });
    let mut worker =
        RunningWorker::start(registry, network, Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "effects-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("effects-1", 0))
        .await;
    let version = wait_for_state(&worker.transport, "effects-1", "suspended").await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Suspended,
            })
    })
    .await;

    PromiseClient::new(worker.transport.clone())
        .resolve("effects-1/5", Value::default())
        .await?;
    worker
        .network
        .deliver_when_ready(execute_payload("effects-1", version))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Completed,
            })
    })
    .await;

    assert!(collector
        .snapshot()
        .contains(&WorkerOperationalEvent::ReplayPerformed {
            replayed_steps: 6,
            matched: true,
        }));
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn replay_does_not_count_pending_journal_steps() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    network.set_status("task.suspend", 300);
    let collector = Collector::default();
    let mut registry = Registry::new();
    registry.register_with_options(
        "workflow",
        |ctx, _args| async move {
            let _ = ctx.step("remote", vec![]).await;
            Err(ClientError::Rejected("retry".to_owned()))
        },
        durable_nats_sdk::worker::RegistrationOptions::new().retry_policy(RetryPolicy {
            max_attempts: 3,
            base_delay_ms: 0,
            max_delay_ms: 0,
            multiplier: 1.0,
            policy_id: None,
        }),
    );
    let mut worker =
        RunningWorker::start(registry, network, Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "pending-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("pending-1", 0))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .iter()
            .filter(|event| {
                **event
                    == (WorkerOperationalEvent::HandlerFinished {
                        outcome: HandlerOutcome::Released,
                    })
            })
            .count()
            >= 1
    })
    .await;

    let version = wait_for_state(&worker.transport, "pending-1", "pending").await;
    worker
        .network
        .deliver_when_ready(execute_payload("pending-1", version))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .iter()
            .filter(|event| {
                **event
                    == (WorkerOperationalEvent::HandlerFinished {
                        outcome: HandlerOutcome::Released,
                    })
            })
            .count()
            >= 2
    })
    .await;

    assert!(!collector
        .snapshot()
        .iter()
        .any(|event| matches!(event, WorkerOperationalEvent::ReplayPerformed { .. })));
    assert!(!collector
        .snapshot()
        .iter()
        .any(|event| matches!(event, WorkerOperationalEvent::WaitLatency { .. })));
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn wait_latency_is_not_emitted_on_a_replacement_worker() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    let collector = Arc::new(Collector::default());
    let new_registry = || {
        let mut registry = Registry::new();
        registry.register("workflow", |ctx, _args| async move {
            ctx.external("wait-1").await?;
            Ok(text("done"))
        });
        registry
    };

    let mut first =
        RunningWorker::start(new_registry(), network.clone(), Some(collector.clone())).await;
    create_root(&first.transport, "replace-1", "workflow").await;
    first
        .network
        .deliver_when_ready(execute_payload("replace-1", 0))
        .await;
    let version = wait_for_state(&first.transport, "replace-1", "suspended").await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Suspended,
            })
    })
    .await;
    first.stop().await?;

    let mut second = RunningWorker::start(new_registry(), network, Some(collector.clone())).await;
    PromiseClient::new(second.transport.clone())
        .resolve("wait-1", text(1))
        .await?;
    second
        .network
        .deliver_when_ready(execute_payload("replace-1", version))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::Completed,
            })
    })
    .await;

    assert!(!collector
        .snapshot()
        .iter()
        .any(|event| matches!(event, WorkerOperationalEvent::WaitLatency { .. })));
    second.stop().await?;
    Ok(())
}

#[tokio::test]
async fn restart_resets_event_stats() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    let mut registry = Registry::new();
    registry.register("workflow", |_ctx, _args| async move { Ok(text("done")) });
    let mut worker = RunningWorker::start(
        registry,
        network,
        Some(Arc::new(|_: &WorkerOperationalEvent| {
            panic!("observer failure");
        })),
    )
    .await;
    create_root(&worker.transport, "restart-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("restart-1", 0))
        .await;
    wait_until(|| worker.stats().failed >= 1).await;
    worker.stop().await?;
    assert!(worker.stats().failed >= 1);

    let restarted = worker.worker.clone();
    let shutdown = Arc::new(Notify::new());
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            restarted
                .start_until(async move { shutdown.notified().await })
                .await
        }
    });
    wait_until(|| worker.stats() == WorkerEventStats::default()).await;
    shutdown.notify_one();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("restarted worker did not stop")??;
    Ok(())
}

#[tokio::test]
async fn release_conflict_finishes_lost_ownership() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    network.set_status("task.release", 409);
    let collector = Collector::default();
    let mut registry = Registry::new();
    registry.register_with_options(
        "workflow",
        |_ctx, _args| async move { Err(ClientError::Rejected("retry".to_owned())) },
        durable_nats_sdk::worker::RegistrationOptions::new().retry_policy(RetryPolicy {
            max_attempts: 2,
            base_delay_ms: 0,
            max_delay_ms: 0,
            multiplier: 1.0,
            policy_id: None,
        }),
    );
    let mut worker =
        RunningWorker::start(registry, network, Some(Arc::new(collector.clone()))).await;
    create_root(&worker.transport, "release-lost-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("release-lost-1", 0))
        .await;
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::LostOwnership,
            })
    })
    .await;
    assert_eq!(
        collector.snapshot(),
        vec![
            WorkerOperationalEvent::HandlerAdmitted,
            WorkerOperationalEvent::OwnershipLost {
                reason: OwnershipLossReason::LeaseConflict,
            },
            WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::LostOwnership,
            },
        ]
    );
    worker.stop().await?;
    Ok(())
}

#[tokio::test]
async fn heartbeat_fencing_conflict_emits_ownership_lost() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    network.set_status("task.heartbeat", 409);
    let collector = Collector::default();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut registry = Registry::new();
    let handler_entered = entered.clone();
    let handler_release = release.clone();
    registry.register("workflow", move |_ctx, _args| {
        let entered = handler_entered.clone();
        let release = handler_release.clone();
        async move {
            entered.notify_one();
            release.notified().await;
            Ok(text("done"))
        }
    });
    let mut worker =
        RunningWorker::start_with_ttl(registry, network, Some(Arc::new(collector.clone())), 1_000)
            .await;
    let promises = PromiseClient::new(worker.transport.clone());
    let (_, _handle) = promises
        .create(
            CreateOptions::new("heartbeat-lost-1", i64::MAX)
                .tag("workflow:target", format!("nats://workers.{GROUP}"))
                .tag("workflow:fn", "workflow"),
        )
        .await?;
    worker
        .network
        .deliver_when_ready(execute_payload("heartbeat-lost-1", 0))
        .await;
    entered.notified().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !collector
        .snapshot()
        .contains(&WorkerOperationalEvent::OwnershipLost {
            reason: OwnershipLossReason::LeaseConflict,
        })
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "heartbeat conflict did not emit ownership_lost"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    release.notify_one();
    wait_until(|| {
        collector
            .snapshot()
            .contains(&WorkerOperationalEvent::HandlerFinished {
                outcome: HandlerOutcome::LostOwnership,
            })
    })
    .await;
    worker.stop().await?;
    Ok(())
}

async fn run_completed_with_observer(
    observer: Option<Arc<dyn WorkerEventObserver>>,
) -> anyhow::Result<(Vec<String>, i64)> {
    let network = Arc::new(TestNetwork::new());
    let mut registry = Registry::new();
    registry.register("step", |_ctx, _args| async move { Ok(text(41)) });
    registry.register("workflow", |ctx, _args| async move {
        let value: i64 = codec::decode(&ctx.step("step", vec![]).await?)?.unwrap_or(0);
        Ok(text(value + 1))
    });
    let mut worker = RunningWorker::start(registry, network.clone(), observer).await;
    let promises = PromiseClient::new(worker.transport.clone());
    let (_, handle) = promises
        .create(
            CreateOptions::new("same-1", i64::MAX)
                .tag("workflow:target", format!("nats://workers.{GROUP}"))
                .tag("workflow:fn", "workflow"),
        )
        .await?;
    worker
        .network
        .deliver_when_ready(execute_payload("same-1", 0))
        .await;
    let result = tokio::time::timeout(Duration::from_secs(2), handle.await_result())
        .await
        .expect("workflow result timed out")?;
    let value: i64 = codec::decode(&result)?.unwrap_or_default();
    worker.stop().await?;
    Ok((network.requests(), value))
}

#[tokio::test]
async fn observer_modes_send_identical_requests() -> anyhow::Result<()> {
    let (baseline_requests, baseline_value) = run_completed_with_observer(None).await?;
    let (throwing_requests, throwing_value) =
        run_completed_with_observer(Some(Arc::new(|_: &WorkerOperationalEvent| -> () {
            panic!("observer failure");
        })))
        .await?;
    let (slow_requests, slow_value) =
        run_completed_with_observer(Some(Arc::new(|_: &WorkerOperationalEvent| {
            std::thread::sleep(Duration::from_millis(2));
        })))
        .await?;

    assert_eq!(baseline_value, 42);
    assert_eq!(throwing_value, baseline_value);
    assert_eq!(slow_value, baseline_value);
    assert_eq!(throwing_requests, baseline_requests);
    assert_eq!(slow_requests, baseline_requests);
    Ok(())
}

#[tokio::test]
async fn never_returning_observer_does_not_delay_handler_settle_or_shutdown() -> anyhow::Result<()>
{
    let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel();
    let observer = move |_: &WorkerOperationalEvent| {
        let _ = entered_tx.send(());
        loop {
            std::thread::park();
        }
    };
    let network = Arc::new(TestNetwork::new());
    let mut registry = Registry::new();
    registry.register("workflow", |_ctx, _args| async move { Ok(text("done")) });
    let mut worker = RunningWorker::start(registry, network, Some(Arc::new(observer))).await;
    let promises = PromiseClient::new(worker.transport.clone());
    let (_, handle) = promises
        .create(
            CreateOptions::new("blocked-1", i64::MAX)
                .tag("workflow:target", format!("nats://workers.{GROUP}"))
                .tag("workflow:fn", "workflow"),
        )
        .await?;
    worker
        .network
        .deliver_when_ready(execute_payload("blocked-1", 0))
        .await;
    tokio::time::timeout(Duration::from_secs(1), entered_rx.recv())
        .await
        .expect("observer was not called")
        .expect("observer signal channel closed");
    tokio::time::timeout(Duration::from_secs(1), handle.await_result())
        .await
        .expect("handler was delayed by the observer")?;
    let started = std::time::Instant::now();
    worker.stop().await?;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(worker.stats().dropped >= 1);
    Ok(())
}

#[tokio::test]
async fn worker_event_stats_reports_observer_failures() -> anyhow::Result<()> {
    let network = Arc::new(TestNetwork::new());
    let mut registry = Registry::new();
    registry.register("workflow", |_ctx, _args| async move { Ok(text("done")) });
    let mut worker = RunningWorker::start(
        registry,
        network,
        Some(Arc::new(|_: &WorkerOperationalEvent| {
            panic!("observer failure");
        })),
    )
    .await;
    create_root(&worker.transport, "stats-1", "workflow").await;
    worker
        .network
        .deliver_when_ready(execute_payload("stats-1", 0))
        .await;
    wait_until(|| worker.stats().failed >= 1).await;
    worker.stop().await?;
    assert!(worker.stats().failed >= 1);
    Ok(())
}

#[tokio::test]
async fn never_returning_observer_does_not_delay_heartbeat() -> anyhow::Result<()> {
    let (observer_tx, mut observer_rx) = tokio::sync::mpsc::unbounded_channel();
    let observer = move |_: &WorkerOperationalEvent| {
        let _ = observer_tx.send(());
        loop {
            std::thread::park();
        }
    };
    let network = Arc::new(TestNetwork::new());
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut registry = Registry::new();
    let handler_entered = entered.clone();
    let handler_release = release.clone();
    registry.register("workflow", move |_ctx, _args| {
        let entered = handler_entered.clone();
        let release = handler_release.clone();
        async move {
            entered.notify_one();
            release.notified().await;
            Ok(text("done"))
        }
    });
    let mut worker =
        RunningWorker::start_with_ttl(registry, network.clone(), Some(Arc::new(observer)), 1_000)
            .await;
    let promises = PromiseClient::new(worker.transport.clone());
    let (_, handle) = promises
        .create(
            CreateOptions::new("heartbeat-1", i64::MAX)
                .tag("workflow:target", format!("nats://workers.{GROUP}"))
                .tag("workflow:fn", "workflow"),
        )
        .await?;
    worker
        .network
        .deliver_when_ready(execute_payload("heartbeat-1", 0))
        .await;
    tokio::time::timeout(Duration::from_secs(1), observer_rx.recv())
        .await
        .expect("observer was not called")
        .expect("observer signal channel closed");
    entered.notified().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while network.request_count("task.heartbeat") < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "heartbeats stopped while the observer was blocked"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(1), handle.await_result())
        .await
        .expect("handler was delayed by the observer")?;
    worker.stop().await?;
    Ok(())
}
