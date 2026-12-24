//! Application retry budget versus transport recovery and replacement.
//!
//! The retry policy budget is worker-local. Transport recovery releases a task
//! without charging an application failure, and a replacement worker starts
//! with an empty counter, so the budget is per worker process rather than per
//! run.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_macros::function;
use durable_nats_sdk::client::Client;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::ChildIdentity;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{worker_subject, Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::replay::{replay, ReplayOutcome};
use durable_nats_sdk::retry::{FailedAttempts, RetryPolicy};
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{process_task, Registry, Worker, WorkerConfig};
use futures::Stream;
use tokio::sync::Notify;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

struct Harness {
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl Harness {
    fn new() -> Self {
        let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
        Self {
            promises: PromiseClient::new(transport.clone()),
            transport,
        }
    }

    fn with_network(network: Arc<dyn Network>) -> Self {
        let transport = Arc::new(Transport::new(network, "test"));
        Self {
            promises: PromiseClient::new(transport.clone()),
            transport,
        }
    }

    async fn start(&self, id: &str, fn_name: &str) {
        self.promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", fn_name),
            )
            .await
            .expect("create root");
    }

    async fn version(&self, id: &str) -> i32 {
        let response = self
            .transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        response.data["task"]["version"].as_i64().unwrap() as i32
    }

    async fn run(&self, registry: &Arc<Registry>, id: &str) -> Result<()> {
        let version = self.version(id).await;
        process_task(
            registry.clone(),
            self.transport.clone(),
            id,
            version,
            "pid",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    }

    async fn run_version(&self, registry: &Arc<Registry>, id: &str, version: i32) -> Result<()> {
        process_task(
            registry.clone(),
            self.transport.clone(),
            id,
            version,
            "pid",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
    }
}

fn immediate_retries(max_attempts: u32) -> RetryPolicy {
    RetryPolicy {
        max_attempts,
        base_delay_ms: 0,
        max_delay_ms: 0,
        multiplier: 1.0,
        policy_id: None,
    }
}

fn worker_for(registry: Arc<Registry>, transport: Arc<Transport>) -> Worker {
    Worker::new(
        WorkerConfig {
            group: "test".to_owned(),
            ..WorkerConfig::default()
        },
        (*registry).clone(),
        transport,
        Arc::new(DependencyMap::new()),
    )
}

#[test]
fn client_retry_attempt_starts_at_zero() {
    let client = Client::local();
    assert_eq!(client.retry_attempt("any-task"), 0);
}

#[test]
fn documented_delay_formula_and_budget_boundaries() {
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 100,
        max_delay_ms: 250,
        multiplier: 2.0,
        policy_id: None,
    };

    let first = policy.delay_after(FailedAttempts::new(1));
    assert!((100..200).contains(&first.as_millis()), "{first:?}");
    let second = policy.delay_after(FailedAttempts::new(2));
    assert!((200..300).contains(&second.as_millis()), "{second:?}");
    let third = policy.delay_after(FailedAttempts::new(3));
    assert!((250..350).contains(&third.as_millis()), "{third:?}");

    assert!(policy.retries_after(FailedAttempts::new(1)));
    assert!(policy.retries_after(FailedAttempts::new(2)));
    assert!(!policy.retries_after(FailedAttempts::new(3)));
    assert!(!RetryPolicy::no_retry().retries_after(FailedAttempts::new(1)));
}

#[tokio::test]
async fn permanent_failure_uses_the_worker_local_counter_and_rejects() {
    let h = Harness::new();
    h.start("permanent", "wf").await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    {
        let seen = seen.clone();
        registry.register_with_policy(
            "wf",
            move |ctx, _| {
                let seen = seen.clone();
                async move {
                    seen.lock()
                        .unwrap()
                        .push((ctx.retry_attempt(), ctx.attempt()));
                    Err(ClientError::Rejected("permanent boom".into()))
                }
            },
            immediate_retries(3),
        );
    }
    let registry = Arc::new(registry);
    let worker = worker_for(registry.clone(), h.transport.clone());

    for expected in [1, 2] {
        h.run(&registry, "permanent").await.unwrap();
        assert!(h.promises.get("permanent").await.unwrap().is_pending());
        assert_eq!(registry.retry_attempt("permanent"), expected);
        assert_eq!(worker.retry_attempt("permanent"), expected);
    }
    h.run(&registry, "permanent").await.unwrap();

    assert_eq!(*seen.lock().unwrap(), vec![(0, 0), (1, 1), (2, 2)]);
    let promise = h.promises.get("permanent").await.unwrap();
    assert!(promise.is_rejected());
    assert_eq!(
        promise.value.data.as_deref(),
        Some(
            ClientError::Rejected("permanent boom".into())
                .to_string()
                .as_str()
        )
    );
    assert_eq!(registry.retry_attempt("permanent"), 0);
    assert_eq!(worker.retry_attempt("permanent"), 0);
}

struct Fault {
    inner: LocalNetwork,
    kind: &'static str,
    remaining: AtomicUsize,
    error: Mutex<Option<ClientError>>,
    hits: AtomicUsize,
}

impl Fault {
    fn new(kind: &'static str, error: ClientError) -> Self {
        Self {
            inner: LocalNetwork::new(),
            kind,
            remaining: AtomicUsize::new(0),
            error: Mutex::new(Some(error)),
            hits: AtomicUsize::new(0),
        }
    }

    fn arm(&self) {
        self.remaining.store(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Network for Fault {
    async fn send(&self, request_json: String) -> Result<String> {
        if self.remaining.load(Ordering::SeqCst) > 0
            && request_json.contains(&format!("\"kind\":\"{}\"", self.kind))
        {
            self.remaining.fetch_sub(1, Ordering::SeqCst);
            self.hits.fetch_add(1, Ordering::SeqCst);
            return Err(self
                .error
                .lock()
                .unwrap()
                .take()
                .expect("fault already used"));
        }
        self.inner.send(request_json).await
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

fn transient_fault() -> ClientError {
    ClientError::ServerError {
        code: 503,
        message: "injected".into(),
    }
}

#[tokio::test]
async fn a_transport_failure_during_a_child_write_is_not_charged() {
    let network = Arc::new(Fault::new("promise.create", transient_fault()));
    let h = Harness::with_network(network.clone());
    h.start("fence", "wf").await;
    network.arm();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    {
        let seen = seen.clone();
        registry.register_with_policy(
            "wf",
            move |ctx, _| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push(ctx.retry_attempt());
                    let _ = ctx.now().await?;
                    Ok(Value::default())
                }
            },
            immediate_retries(1),
        );
    }
    let registry = Arc::new(registry);

    h.run(&registry, "fence").await.unwrap();
    assert_eq!(network.hits.load(Ordering::SeqCst), 1);
    assert_eq!(registry.retry_attempt("fence"), 0);
    assert!(h.promises.get("fence").await.unwrap().is_pending());

    h.run(&registry, "fence").await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![0, 0]);
    assert_eq!(registry.retry_attempt("fence"), 0);
    assert!(h.promises.get("fence").await.unwrap().is_resolved());
}

#[tokio::test]
async fn a_5xx_during_suspend_is_not_charged() {
    let network = Arc::new(Fault::new("task.suspend", transient_fault()));
    let h = Harness::with_network(network.clone());
    h.start("suspend", "wf").await;
    network.arm();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    {
        let seen = seen.clone();
        registry.register_with_policy(
            "wf",
            move |ctx, _| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push(ctx.retry_attempt());
                    ctx.sleep(Duration::from_secs(60)).await?;
                    Ok(Value::default())
                }
            },
            immediate_retries(1),
        );
    }
    let registry = Arc::new(registry);

    h.run(&registry, "suspend").await.unwrap();
    assert_eq!(network.hits.load(Ordering::SeqCst), 1);
    assert_eq!(registry.retry_attempt("suspend"), 0);

    h.run(&registry, "suspend").await.unwrap();
    assert_eq!(registry.retry_attempt("suspend"), 0);
    assert!(h.promises.get("suspend").await.unwrap().is_pending());

    h.promises
        .resolve("suspend/0", Value::default())
        .await
        .unwrap();
    h.run(&registry, "suspend").await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![0, 0, 0]);
    assert!(h.promises.get("suspend").await.unwrap().is_resolved());
}

#[tokio::test]
async fn a_503_during_settle_uses_the_fulfilment_retry_and_is_not_charged() {
    let network = Arc::new(Fault::new("task.fulfill", transient_fault()));
    let h = Harness::with_network(network.clone());
    h.start("settle", "wf").await;
    network.arm();
    let mut registry = Registry::new();
    registry.register_with_policy(
        "wf",
        |_ctx, _| async move { Ok(Value::default()) },
        immediate_retries(1),
    );
    let registry = Arc::new(registry);

    h.run(&registry, "settle").await.unwrap();

    assert_eq!(network.hits.load(Ordering::SeqCst), 1);
    assert_eq!(registry.retry_attempt("settle"), 0);
    assert!(h.promises.get("settle").await.unwrap().is_resolved());
}

#[tokio::test]
async fn a_5xx_heartbeat_is_not_charged() {
    let network = Arc::new(Fault::new("task.heartbeat", transient_fault()));
    let h = Harness::with_network(network.clone());
    h.start("heartbeat", "wf").await;
    network.arm();
    let mut registry = Registry::new();
    registry.register_with_policy(
        "wf",
        |_ctx, _| async move {
            tokio::time::sleep(Duration::from_millis(700)).await;
            Ok(Value::default())
        },
        immediate_retries(1),
    );
    let registry = Arc::new(registry);

    let version = h.version("heartbeat").await;
    // The heartbeat loop fires at ttl / 2 with a 500 ms floor. Use the
    // shortest lease that still lets the 700 ms handler finish after a
    // failed heartbeat instead of expiring the lease mid-handler.
    process_task(
        registry.clone(),
        h.transport.clone(),
        "heartbeat",
        version,
        "pid",
        1_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .unwrap();

    assert!(network.hits.load(Ordering::SeqCst) >= 1);
    assert_eq!(registry.retry_attempt("heartbeat"), 0);
    assert!(h.promises.get("heartbeat").await.unwrap().is_resolved());
}

#[tokio::test]
async fn an_application_failure_is_charged_even_when_the_release_fails() {
    let network = Arc::new(Fault::new("task.release", transient_fault()));
    let h = Harness::with_network(network.clone());
    h.start("release", "wf").await;
    network.arm();
    let mut registry = Registry::new();
    registry.register_with_policy(
        "wf",
        |_ctx, _| async move { Err(ClientError::Rejected("boom".into())) },
        immediate_retries(3),
    );
    let registry = Arc::new(registry);

    assert!(h.run(&registry, "release").await.is_err());
    assert_eq!(registry.retry_attempt("release"), 1);
}

#[tokio::test]
async fn a_lease_conflict_at_acquire_clears_the_local_budget() {
    let h = Harness::new();
    h.start("lease", "wf").await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    {
        let seen = seen.clone();
        registry.register_with_policy(
            "wf",
            move |ctx, _| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push(ctx.retry_attempt());
                    Err(ClientError::Rejected("boom".into()))
                }
            },
            immediate_retries(3),
        );
    }
    let registry = Arc::new(registry);

    h.run(&registry, "lease").await.unwrap();
    assert_eq!(registry.retry_attempt("lease"), 1);

    let stolen_version = h.version("lease").await;
    h.transport
        .send(
            "task.acquire",
            serde_json::json!({
                "id": "lease",
                "version": stolen_version,
                "pid": "other",
                "ttl": 30_000,
            }),
        )
        .await
        .unwrap();

    assert!(h
        .run_version(&registry, "lease", stolen_version)
        .await
        .is_err());
    assert_eq!(registry.retry_attempt("lease"), 0);

    h.transport
        .send(
            "task.release",
            serde_json::json!({ "id": "lease", "version": stolen_version + 1 }),
        )
        .await
        .unwrap();
    h.run(&registry, "lease").await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![0, 0]);
    assert_eq!(registry.retry_attempt("lease"), 1);
}

#[tokio::test]
async fn suspension_does_not_spend_the_budget() {
    let h = Harness::new();
    h.start("suspend-budget", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let calls = calls.clone();
        registry.register_with_policy(
            "wf",
            move |ctx, _| {
                let calls = calls.clone();
                async move {
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        return Err(ClientError::Rejected("boom".into()));
                    }
                    ctx.sleep(Duration::from_secs(60)).await?;
                    Ok(Value::default())
                }
            },
            immediate_retries(3),
        );
    }
    let registry = Arc::new(registry);

    h.run(&registry, "suspend-budget").await.unwrap();
    assert_eq!(registry.retry_attempt("suspend-budget"), 1);

    h.run(&registry, "suspend-budget").await.unwrap();
    assert_eq!(registry.retry_attempt("suspend-budget"), 1);
    assert!(h.promises.get("suspend-budget").await.unwrap().is_pending());
}

#[tokio::test]
async fn a_transient_error_from_the_workflow_is_not_charged() {
    let h = Harness::new();
    h.start("transient-budget", "wf").await;
    let mut registry = Registry::new();
    registry.register_with_policy(
        "wf",
        |_, _| async { Err(ClientError::Transient("dependency unavailable".into())) },
        immediate_retries(2),
    );
    let registry = Arc::new(registry);

    // More runs than the budget allows: a charged run would reject the promise.
    for _ in 0..3 {
        h.run(&registry, "transient-budget").await.unwrap();
        assert_eq!(registry.retry_attempt("transient-budget"), 0);
    }
    assert!(h
        .promises
        .get("transient-budget")
        .await
        .unwrap()
        .is_pending());
}

static FAIL_BEFORE_BRANCH: AtomicBool = AtomicBool::new(true);

fn branch_step(ctx: &Context) -> &'static str {
    if ctx.retry_attempt() == 0 {
        "beta"
    } else {
        "alpha"
    }
}

#[function]
async fn branching_workflow(ctx: Context) -> Result<String> {
    if FAIL_BEFORE_BRANCH.swap(false, Ordering::SeqCst) {
        return Err(ClientError::Rejected("early".into()));
    }
    let step = branch_step(&ctx);
    let _ = ctx.step(step, vec![]).await?;
    Err(ClientError::Rejected("after branch".into()))
}

fn branching_registry() -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("alpha", |_ctx, _| async move {
        codec::encode(&"alpha".to_owned())
    });
    registry.register("beta", |_ctx, _| async move {
        codec::encode(&"beta".to_owned())
    });
    registry.register_with_policy("wf", branching_workflow, immediate_retries(5));
    Arc::new(registry)
}

#[tokio::test]
async fn a_branch_on_the_attempt_counter_diverges_at_replay_after_replacement() {
    FAIL_BEFORE_BRANCH.store(true, Ordering::SeqCst);
    let h = Harness::new();
    h.start("branch", "wf").await;
    let worker_one = branching_registry();

    h.run(&worker_one, "branch").await.unwrap();
    h.run(&worker_one, "branch").await.unwrap();
    assert_eq!(worker_one.retry_attempt("branch"), 2);

    let report = replay(h.transport.clone(), &worker_one, "branch")
        .await
        .unwrap();
    match report.outcome {
        ReplayOutcome::Diverged {
            child_id,
            expected,
            found,
        } => {
            assert_eq!(child_id, "branch/0");
            assert_eq!(expected, ChildIdentity::Function("alpha".to_owned()));
            assert_eq!(found, ChildIdentity::Function("beta".to_owned()));
        }
        other => panic!("expected attempt-counter divergence, got {other:?}"),
    }

    let worker_two = branching_registry();
    assert_eq!(worker_two.retry_attempt("branch"), 0);
    h.run(&worker_two, "branch").await.unwrap();
    assert_eq!(worker_two.retry_attempt("branch"), 0);
    assert!(h.promises.get("branch").await.unwrap().is_pending());
}

#[tokio::test]
async fn a_replacement_worker_starts_with_a_fresh_budget() {
    let h = Harness::new();
    h.start("replacement", "wf").await;
    let seen_one = Arc::new(Mutex::new(Vec::new()));
    let mut registry_one = Registry::new();
    {
        let seen_one = seen_one.clone();
        registry_one.register_with_policy(
            "wf",
            move |ctx, _| {
                let seen_one = seen_one.clone();
                async move {
                    seen_one.lock().unwrap().push(ctx.retry_attempt());
                    Err(ClientError::Rejected("boom".into()))
                }
            },
            immediate_retries(3),
        );
    }
    let registry_one = Arc::new(registry_one);
    let worker_one = worker_for(registry_one.clone(), h.transport.clone());

    h.run(&registry_one, "replacement").await.unwrap();
    h.run(&registry_one, "replacement").await.unwrap();
    assert_eq!(*seen_one.lock().unwrap(), vec![0, 1]);
    assert_eq!(worker_one.retry_attempt("replacement"), 2);

    let seen_two = Arc::new(Mutex::new(Vec::new()));
    let mut registry_two = Registry::new();
    {
        let seen_two = seen_two.clone();
        registry_two.register_with_policy(
            "wf",
            move |ctx, _| {
                let seen_two = seen_two.clone();
                async move {
                    let attempt = ctx.retry_attempt();
                    seen_two.lock().unwrap().push(attempt);
                    if attempt < 2 {
                        Err(ClientError::Rejected("boom".into()))
                    } else {
                        Ok(Value::default())
                    }
                }
            },
            immediate_retries(3),
        );
    }
    let registry_two = Arc::new(registry_two);
    let worker_two = worker_for(registry_two.clone(), h.transport.clone());
    assert_eq!(worker_two.retry_attempt("replacement"), 0);

    h.run(&registry_two, "replacement").await.unwrap();
    h.run(&registry_two, "replacement").await.unwrap();
    h.run(&registry_two, "replacement").await.unwrap();

    assert_eq!(*seen_two.lock().unwrap(), vec![0, 1, 2]);
    assert_eq!(worker_two.retry_attempt("replacement"), 0);
    assert_eq!(worker_one.retry_attempt("replacement"), 2);
    assert!(h.promises.get("replacement").await.unwrap().is_resolved());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker or an existing broker"]
async fn live_replacement_worker_starts_with_a_fresh_budget() -> anyhow::Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env().broker_only()).await
    else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    anyhow::ensure!(
        nats_url.starts_with("nats://127.0.0.1:") || nats_url.starts_with("nats://[::1]:"),
        "retry replacement regression requires a literal-loopback broker"
    );
    let group = format!("retry-replacement-{}", std::process::id());
    let h = Harness::new();
    h.start("live-replacement", "wf").await;

    let mut registry_one = Registry::new();
    let seen_one = Arc::new(Mutex::new(Vec::new()));
    {
        let seen_one = seen_one.clone();
        registry_one.register_with_policy(
            "wf",
            move |ctx, _| {
                let seen_one = seen_one.clone();
                async move {
                    seen_one.lock().unwrap().push(ctx.retry_attempt());
                    Err(ClientError::Rejected("boom".into()))
                }
            },
            immediate_retries(3),
        );
    }
    let registry_one = Arc::new(registry_one);
    let worker_one = Worker::new(
        WorkerConfig {
            nats_url: nats_url.clone(),
            group: group.clone(),
            pid: "retry-worker-one".to_owned(),
            ttl: 30_000,
            ..WorkerConfig::default()
        },
        (*registry_one).clone(),
        h.transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    let shutdown_one = Arc::new(Notify::new());
    let worker_one_task = {
        let shutdown = shutdown_one.clone();
        tokio::spawn(async move { worker_one.start_until(shutdown.notified()).await })
    };

    let nats = async_nats::connect(&nats_url).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    publish_execute(
        &nats,
        &group,
        "live-replacement",
        h.version("live-replacement").await,
    )
    .await?;
    wait_for(|| registry_one.retry_attempt("live-replacement") == 1).await;
    publish_execute(
        &nats,
        &group,
        "live-replacement",
        h.version("live-replacement").await,
    )
    .await?;
    wait_for(|| registry_one.retry_attempt("live-replacement") == 2).await;
    assert_eq!(*seen_one.lock().unwrap(), vec![0, 1]);

    shutdown_one.notify_one();
    worker_one_task.await??;

    let mut registry_two = Registry::new();
    let seen_two = Arc::new(Mutex::new(Vec::new()));
    {
        let seen_two = seen_two.clone();
        registry_two.register_with_policy(
            "wf",
            move |ctx, _| {
                let seen_two = seen_two.clone();
                async move {
                    let attempt = ctx.retry_attempt();
                    seen_two.lock().unwrap().push(attempt);
                    if attempt < 2 {
                        Err(ClientError::Rejected("boom".into()))
                    } else {
                        Ok(Value::default())
                    }
                }
            },
            immediate_retries(3),
        );
    }
    let registry_two = Arc::new(registry_two);
    let worker_two = Worker::new(
        WorkerConfig {
            nats_url: nats_url.clone(),
            group: group.clone(),
            pid: "retry-worker-two".to_owned(),
            ttl: 30_000,
            ..WorkerConfig::default()
        },
        (*registry_two).clone(),
        h.transport.clone(),
        Arc::new(DependencyMap::new()),
    );
    let shutdown_two = Arc::new(Notify::new());
    let worker_two_task = {
        let shutdown = shutdown_two.clone();
        tokio::spawn(async move { worker_two.start_until(shutdown.notified()).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;

    publish_execute(
        &nats,
        &group,
        "live-replacement",
        h.version("live-replacement").await,
    )
    .await?;
    wait_for(|| registry_two.retry_attempt("live-replacement") == 1).await;
    publish_execute(
        &nats,
        &group,
        "live-replacement",
        h.version("live-replacement").await,
    )
    .await?;
    wait_for(|| registry_two.retry_attempt("live-replacement") == 2).await;
    publish_execute(
        &nats,
        &group,
        "live-replacement",
        h.version("live-replacement").await,
    )
    .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let promise = loop {
        let promise = h.promises.get("live-replacement").await?;
        if promise.is_resolved() {
            break promise;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "replacement worker did not settle the task within 10s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(promise.is_resolved());
    assert_eq!(*seen_two.lock().unwrap(), vec![0, 1, 2]);
    assert_eq!(registry_one.retry_attempt("live-replacement"), 2);
    assert_eq!(registry_two.retry_attempt("live-replacement"), 0);

    shutdown_two.notify_one();
    worker_two_task.await??;
    live.close().await?;
    Ok(())
}

async fn publish_execute(
    nats: &async_nats::Client,
    group: &str,
    id: &str,
    version: i32,
) -> anyhow::Result<()> {
    let payload = serde_json::json!({
        "kind": "execute",
        "data": { "task": { "id": id, "version": version } },
    });
    nats.publish(worker_subject(group), payload.to_string().into())
        .await?;
    Ok(())
}

async fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "condition not met within 10s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
