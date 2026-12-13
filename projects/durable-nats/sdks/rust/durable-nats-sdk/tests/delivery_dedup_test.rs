//! A task message delivered twice must not acquire or run the task twice.
//! All tests run against `LocalNetwork`, no Docker or NATS needed.

use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::worker::{
    process_delivery, InflightDeliveries, RegistrationOptions, Registry, TaskDelivery,
};
use futures::Stream;
use tokio::sync::Notify;

struct CountingAcquires {
    inner: LocalNetwork,
    acquires: AtomicU32,
}

#[async_trait]
impl Network for CountingAcquires {
    async fn send(&self, request_json: String) -> Result<String> {
        let v = serde_json::from_str::<serde_json::Value>(&request_json).unwrap();
        if v["kind"] == "task.acquire" {
            self.acquires.fetch_add(1, Ordering::SeqCst);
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

struct Harness {
    network: Arc<CountingAcquires>,
    transport: Arc<Transport>,
    inflight: InflightDeliveries,
}

impl Harness {
    async fn new(id: &str) -> Self {
        let network = Arc::new(CountingAcquires {
            inner: LocalNetwork::new(),
            acquires: AtomicU32::new(0),
        });
        let transport = Arc::new(Transport::new(network.clone(), "test"));
        PromiseClient::new(transport.clone())
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", "wf"),
            )
            .await
            .expect("create root");
        Self {
            network,
            transport,
            inflight: InflightDeliveries::new(),
        }
    }

    async fn deliver(&self, registry: &Arc<Registry>, id: &str, version: i32) -> bool {
        process_delivery(
            &self.inflight,
            registry.clone(),
            self.transport.clone(),
            id,
            version,
            "pid",
            30_000,
            Arc::new(DependencyMap::new()),
        )
        .await
        .expect("process_delivery")
    }

    async fn task_version(&self, id: &str) -> i32 {
        let resp = self
            .transport
            .send("task.get", serde_json::json!({ "id": id }))
            .await
            .expect("task.get");
        resp.data["task"]["version"].as_i64().unwrap() as i32
    }

    fn acquires(&self) -> u32 {
        self.network.acquires.load(Ordering::SeqCst)
    }
}

fn no_retry() -> RegistrationOptions {
    RegistrationOptions::new().retry_policy(RetryPolicy::no_retry())
}

#[tokio::test]
async fn concurrent_duplicate_delivery_runs_once() {
    let h = Arc::new(Harness::new("dup").await);
    let runs = Arc::new(AtomicU32::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let mut registry = Registry::new();
    {
        let (runs, started, release) = (runs.clone(), started.clone(), release.clone());
        registry.register_with_options(
            "wf",
            move |_ctx, _| {
                let (runs, started, release) = (runs.clone(), started.clone(), release.clone());
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    release.notified().await;
                    codec::encode(&"done")
                }
            },
            no_retry(),
        );
    }
    let registry = Arc::new(registry);

    let first = {
        let (h, registry) = (h.clone(), registry.clone());
        tokio::spawn(async move { h.deliver(&registry, "dup", 0).await })
    };
    started.notified().await;

    assert!(
        !h.deliver(&registry, "dup", 0).await,
        "duplicate must be dropped"
    );

    release.notify_one();
    assert!(first.await.unwrap());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(h.acquires(), 1);
}

#[tokio::test]
async fn higher_version_redelivery_after_finish_still_runs() {
    let h = Harness::new("retry").await;
    let runs = Arc::new(AtomicU32::new(0));

    let mut registry = Registry::new();
    {
        let runs = runs.clone();
        registry.register_with_options(
            "wf",
            move |_ctx, _| {
                let runs = runs.clone();
                async move {
                    if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                        Err(ClientError::Transient("first attempt".into()))
                    } else {
                        codec::encode(&"done")
                    }
                }
            },
            no_retry(),
        );
    }
    let registry = Arc::new(registry);

    assert!(h.deliver(&registry, "retry", 0).await);
    let next = h.task_version("retry").await;
    assert!(next > 0);
    assert!(h.deliver(&registry, "retry", next).await);
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(h.acquires(), 2);
}

#[test]
fn claim_is_released_when_dropped() {
    let inflight = InflightDeliveries::new();
    let claim = inflight
        .claim(TaskDelivery::new("t", 1))
        .expect("first claim");
    assert!(inflight.claim(TaskDelivery::new("t", 1)).is_none());
    assert!(inflight.claim(TaskDelivery::new("t", 2)).is_some());
    drop(claim);
    assert!(inflight.claim(TaskDelivery::new("t", 1)).is_some());
}
