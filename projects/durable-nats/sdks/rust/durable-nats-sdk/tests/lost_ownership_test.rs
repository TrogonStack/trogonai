//! Offline coverage for task mutations refused after ownership moves.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::{Value, VERSION};
use durable_nats_sdk::worker::{process_task, Registry};
use futures::Stream;
use serde_json::{json, Value as Json};
use tokio::sync::Notify;

const TARGET: &str = "nats://workers.test";

struct Harness {
    fallback: Arc<LocalNetwork>,
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Harness {
    fn new() -> Self {
        let fallback = Arc::new(LocalNetwork::new());
        let transport = Arc::new(Transport::new(fallback.clone(), "test"));
        let promises = PromiseClient::new(transport.clone());
        Self {
            fallback,
            transport,
            promises,
        }
    }

    async fn create_task(&self, id: &str, function: &str) {
        self.promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", TARGET)
                    .tag("workflow:fn", function),
            )
            .await
            .expect("create task");
    }

    async fn version(&self, id: &str) -> i32 {
        let response = self
            .transport
            .send("task.get", json!({"id": id}))
            .await
            .expect("task.get");
        response.data["task"]["version"].as_i64().unwrap() as i32
    }

    async fn task_state(&self, id: &str) -> String {
        let response = self
            .transport
            .send("task.get", json!({"id": id}))
            .await
            .expect("task.get");
        response.data["task"]["state"].as_str().unwrap().to_owned()
    }

    fn transport_through(&self, network: Arc<RefusingNetwork>) -> Arc<Transport> {
        Arc::new(Transport::new(network, "test"))
    }
}

#[derive(Clone, Copy)]
enum Reply {
    Conflict,
    WrongKindConflict,
}

struct RefusingNetwork {
    fallback: Arc<LocalNetwork>,
    target_kind: &'static str,
    reply: Reply,
    hits: AtomicUsize,
    requests: Mutex<Vec<Json>>,
}

impl RefusingNetwork {
    fn new(fallback: Arc<LocalNetwork>, target_kind: &'static str, reply: Reply) -> Self {
        Self {
            fallback,
            target_kind,
            reply,
            hits: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn count(&self, kind: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["kind"] == kind)
            .count()
    }
}

#[async_trait]
impl Network for RefusingNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        self.requests.lock().unwrap().push(request.clone());
        if request["kind"] != self.target_kind {
            return self.fallback.send(request_json).await;
        }

        self.hits.fetch_add(1, Ordering::SeqCst);
        let kind = match self.reply {
            Reply::Conflict => self.target_kind,
            Reply::WrongKindConflict => "future.operation",
        };
        Ok(json!({
            "kind": kind,
            "head": {
                "corrId": request["head"]["corrId"],
                "status": 409,
                "version": VERSION,
            },
            "data": "conflict",
        })
        .to_string())
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.fallback.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.fallback.new_inbox()
    }
}

fn registry_ok(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |_ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Value::default())
        }
    });
    Arc::new(registry)
}

fn registry_failing(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register_with_policy(
        "wf",
        move |_ctx, _args| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(ClientError::Rejected("boom".to_owned()))
            }
        },
        RetryPolicy {
            max_attempts: 2,
            base_delay_ms: 0,
            max_delay_ms: 0,
            multiplier: 1.0,
            policy_id: None,
        },
    );
    Arc::new(registry)
}

fn registry_remote_step(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let _ = ctx.step("remote-child", Vec::new()).await?;
            Ok(Value::default())
        }
    });
    Arc::new(registry)
}

fn registry_catches_suspend_conflict(
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |ctx, _args| {
        let calls = calls.clone();
        let entered = entered.clone();
        let release = release.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            match ctx.step("remote-child", Vec::new()).await {
                Err(ClientError::LeaseLost(_)) => {
                    entered.notify_one();
                    release.notified().await;
                    Ok(Value::default())
                }
                Err(error) => Err(error),
                Ok(_) => panic!("the child was not expected to settle"),
            }
        }
    });
    Arc::new(registry)
}

fn registry_nested_catches_suspend_conflict(
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", |ctx, _args| async move {
        ctx.step("local-child", Vec::new()).await?;
        Ok(Value::default())
    });
    registry.register("local-child", move |ctx, _args| {
        let calls = calls.clone();
        let entered = entered.clone();
        let release = release.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            match ctx.step("remote-child", Vec::new()).await {
                Err(ClientError::LeaseLost(_)) => {
                    entered.notify_one();
                    release.notified().await;
                    Ok(Value::default())
                }
                Err(error) => Err(error),
                Ok(_) => panic!("the child was not expected to settle"),
            }
        }
    });
    Arc::new(registry)
}

fn registry_blocking(
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |_ctx, _args| {
        let calls = calls.clone();
        let entered = entered.clone();
        let release = release.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            entered.notify_one();
            release.notified().await;
            Ok(Value::default())
        }
    });
    Arc::new(registry)
}

async fn run_with(
    harness: &Harness,
    registry: Arc<Registry>,
    network: Arc<RefusingNetwork>,
    id: &str,
) -> Result<()> {
    let version = harness.version(id).await;
    process_task(
        registry,
        harness.transport_through(network),
        id,
        version,
        "pid",
        1_000,
        Arc::new(DependencyMap::new()),
    )
    .await
}

#[tokio::test]
async fn acquire_conflict_runs_no_handler_and_sends_no_mutation() {
    let harness = Harness::new();
    harness.create_task("acquire-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let network = Arc::new(RefusingNetwork::new(
        harness.fallback.clone(),
        "task.acquire",
        Reply::Conflict,
    ));

    let result = run_with(
        &harness,
        registry_ok(calls.clone()),
        network.clone(),
        "acquire-409",
    )
    .await;

    assert!(matches!(
        result,
        Err(ClientError::ServerError { code: 409, .. })
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(network.hits(), 1);
    assert_eq!(network.count("task.release"), 0);
    assert_eq!(network.count("task.fulfill"), 0);
    assert_eq!(network.count("task.heartbeat"), 0);
}

#[tokio::test]
async fn fulfill_conflict_is_sent_once_and_abandons_without_release() {
    let harness = Harness::new();
    harness.create_task("fulfill-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let network = Arc::new(RefusingNetwork::new(
        harness.fallback.clone(),
        "task.fulfill",
        Reply::Conflict,
    ));
    let registry = registry_ok(calls.clone());

    let result = run_with(&harness, registry.clone(), network.clone(), "fulfill-409").await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.count("task.fulfill"), 1);
    assert_eq!(network.count("task.release"), 0);
    assert_eq!(registry.retry_attempt("fulfill-409"), 0);
    assert_eq!(harness.task_state("fulfill-409").await, "acquired");
}

#[tokio::test]
async fn release_conflict_is_sent_once_without_further_mutation() {
    let harness = Harness::new();
    harness.create_task("release-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let network = Arc::new(RefusingNetwork::new(
        harness.fallback.clone(),
        "task.release",
        Reply::Conflict,
    ));
    let registry = registry_failing(calls.clone());

    let result = run_with(&harness, registry.clone(), network.clone(), "release-409").await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.count("task.release"), 1);
    assert_eq!(network.count("task.fulfill"), 0);
    assert_eq!(registry.retry_attempt("release-409"), 0);
}

#[tokio::test]
async fn suspend_conflict_abandons_without_release_or_retry_budget() {
    let harness = Harness::new();
    harness.create_task("suspend-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let network = Arc::new(RefusingNetwork::new(
        harness.fallback.clone(),
        "task.suspend",
        Reply::Conflict,
    ));
    let registry = registry_remote_step(calls.clone());

    let result = run_with(&harness, registry.clone(), network.clone(), "suspend-409").await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.count("task.suspend"), 1);
    assert_eq!(network.count("task.release"), 0);
    assert_eq!(network.count("task.fulfill"), 0);
    assert_eq!(registry.retry_attempt("suspend-409"), 0);
}

#[tokio::test]
async fn suspend_conflict_stops_heartbeat_before_the_handler_returns() {
    let harness = Harness::new();
    harness.create_task("suspend-heartbeat-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let network = Arc::new(RefusingNetwork::new(
        harness.fallback.clone(),
        "task.suspend",
        Reply::Conflict,
    ));
    let registry =
        registry_catches_suspend_conflict(calls.clone(), entered.clone(), release.clone());
    let transport = harness.transport_through(network.clone());
    let version = harness.version("suspend-heartbeat-409").await;

    let task = tokio::spawn(async move {
        process_task(
            registry,
            transport,
            "suspend-heartbeat-409",
            version,
            "pid",
            1_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("the handler did not observe the suspend conflict");
    let heartbeats_at_refusal = network.count("task.heartbeat");
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(network.count("task.heartbeat"), heartbeats_at_refusal);

    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("handler did not finish")
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.count("task.suspend"), 1);
    assert_eq!(network.count("task.release"), 0);
    assert_eq!(network.count("task.fulfill"), 0);
}

#[tokio::test]
async fn nested_suspend_conflict_stops_the_root_heartbeat() {
    let harness = Harness::new();
    harness
        .create_task("nested-suspend-heartbeat-409", "wf")
        .await;
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let network = Arc::new(RefusingNetwork::new(
        harness.fallback.clone(),
        "task.suspend",
        Reply::Conflict,
    ));
    let registry =
        registry_nested_catches_suspend_conflict(calls.clone(), entered.clone(), release.clone());
    let transport = harness.transport_through(network.clone());
    let version = harness.version("nested-suspend-heartbeat-409").await;

    let task = tokio::spawn(async move {
        process_task(
            registry,
            transport,
            "nested-suspend-heartbeat-409",
            version,
            "pid",
            1_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("the nested handler did not observe the suspend conflict");
    let heartbeats_at_refusal = network.count("task.heartbeat");
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(network.count("task.heartbeat"), heartbeats_at_refusal);

    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("handler did not finish")
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.count("task.release"), 0);
    assert_eq!(network.count("task.fulfill"), 0);
}

#[tokio::test]
async fn heartbeat_conflict_stops_that_heartbeat() {
    let harness = Harness::new();
    harness.create_task("heartbeat-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let network = Arc::new(RefusingNetwork::new(
        harness.fallback.clone(),
        "task.heartbeat",
        Reply::Conflict,
    ));
    let registry = registry_blocking(calls.clone(), entered.clone(), release.clone());
    let transport = harness.transport_through(network.clone());
    let version = harness.version("heartbeat-409").await;

    let task = tokio::spawn(async move {
        process_task(
            registry,
            transport,
            "heartbeat-409",
            version,
            "pid",
            1_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("handler did not start");
    tokio::time::timeout(Duration::from_secs(2), async {
        while network.hits() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("heartbeat was not sent");
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(network.hits(), 1, "the refused heartbeat was retried");

    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("handler did not finish")
        .unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.count("task.release"), 0);
    assert_eq!(network.count("task.fulfill"), 0);
}

#[tokio::test]
async fn unrecognized_409_envelope_is_not_lost_ownership() {
    let harness = Harness::new();
    harness.create_task("wrong-kind-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let network = Arc::new(RefusingNetwork::new(
        harness.fallback.clone(),
        "task.fulfill",
        Reply::WrongKindConflict,
    ));

    let result = run_with(
        &harness,
        registry_ok(calls.clone()),
        network.clone(),
        "wrong-kind-409",
    )
    .await;

    let error = result.expect_err("an unrecognized reply must remain an error");
    assert!(error.is_ambiguous_reply(), "{error:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.count("task.fulfill"), 1);
    assert_eq!(network.count("task.release"), 0);
}

#[tokio::test]
async fn promise_settle_returns_the_first_settlement() {
    let harness = Harness::new();
    harness
        .promises
        .create(CreateOptions::new("settled-child", i64::MAX))
        .await
        .expect("create child");
    let first = Value {
        headers: None,
        data: Some("first".to_owned()),
    };

    harness
        .promises
        .resolve("settled-child", first.clone())
        .await
        .expect("first settlement");
    let second = harness
        .promises
        .reject(
            "settled-child",
            Value {
                headers: None,
                data: Some("second".to_owned()),
            },
        )
        .await
        .expect("idempotent settlement");

    assert_eq!(second.state, "resolved");
    assert_eq!(second.value.data, first.data);
    assert_eq!(second.value.headers, first.headers);
}
