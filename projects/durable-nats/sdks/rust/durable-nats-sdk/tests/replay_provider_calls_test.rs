//! Replay's network boundary, provider-call accounting, and ambient authority.

use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::durable::ARGS_TAG;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{Network, NetworkConnectionState, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::replay::{replay, ReadOnlyNetwork, ReplayOutcome};
use durable_nats_sdk::wire::{Value, VERSION};
use durable_nats_sdk::worker::{process_task, Registry};
use futures::Stream;
use serde_json::{json, Value as JsonValue};

struct StubNetwork {
    sent: Mutex<Vec<String>>,
}

#[async_trait]
impl Network for StubNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: JsonValue = serde_json::from_str(&request_json)?;
        let kind = request["kind"].as_str().unwrap_or("").to_owned();
        self.sent.lock().expect("sent").push(kind.clone());
        Ok(json!({
            "kind": kind,
            "head": { "corrId": "", "status": 200, "version": VERSION },
            "data": {},
        })
        .to_string())
    }

    async fn subscribe(
        &self,
        _subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        Ok(Box::pin(futures::stream::empty()))
    }

    fn new_inbox(&self) -> String {
        "_INBOX.stub".to_owned()
    }
}

fn request(kind: &str) -> String {
    json!({
        "kind": kind,
        "head": { "corrId": "", "version": VERSION },
        "data": { "id": "root" },
    })
    .to_string()
}

#[tokio::test]
async fn read_only_network_rejects_writes_at_the_replay_boundary() {
    let inner = Arc::new(StubNetwork {
        sent: Mutex::new(Vec::new()),
    });
    let network = ReadOnlyNetwork::new(inner.clone());

    network
        .send(request("promise.get"))
        .await
        .expect("read passes through");
    network
        .send(request("promise.search"))
        .await
        .expect("search passes through");
    let error = network
        .send(request("promise.settle"))
        .await
        .expect_err("write is rejected");
    assert!(matches!(
        error,
        ClientError::ReplayReadOnly { operation } if operation == "promise.settle"
    ));
    assert!(network.subscribe("subject").await.is_err());
    assert_eq!(
        inner.sent.lock().expect("sent").as_slice(),
        ["promise.get", "promise.search"],
        "only the read may reach the wrapped network"
    );
}

struct SpyNetwork {
    inner: Arc<LocalNetwork>,
    kinds: Mutex<Vec<String>>,
}

#[async_trait]
impl Network for SpyNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: JsonValue = serde_json::from_str(&request_json)?;
        self.kinds
            .lock()
            .expect("kinds")
            .push(request["kind"].as_str().unwrap_or("").to_owned());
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

    fn connection_state(&self) -> NetworkConnectionState {
        self.inner.connection_state()
    }
}

fn text(value: &str) -> Value {
    codec::encode(&value).expect("encode")
}

async fn settle_run(
    network: Arc<SpyNetwork>,
    seen: Option<Arc<Mutex<Vec<String>>>>,
) -> Arc<Registry> {
    let transport = Arc::new(Transport::new(network, "replay-provider"));
    let promises = PromiseClient::new(transport.clone());
    let mut registry = Registry::new();
    registry.register("a", |_ctx, _args| async move { Ok(text("child")) });
    match seen {
        Some(seen) => registry.register("wf", move |ctx, _args| {
            let seen = seen.clone();
            async move {
                ctx.step("a", vec![]).await?;
                seen.lock()
                    .expect("seen")
                    .push(std::env::var("DURABLE_REPLAY_AMBIENT").unwrap_or_default());
                Ok(text("done"))
            }
        }),
        None => registry.register("wf", |ctx, _args| async move {
            ctx.step("a", vec![]).await?;
            Ok(text("done"))
        }),
    }
    let registry = Arc::new(registry);

    promises
        .create(
            CreateOptions::new("replay-root", i64::MAX)
                .param(codec::encode(&Vec::<Value>::new()).expect("args"))
                .tag("workflow:fn", "wf")
                .tag("workflow:target", "nats://workers.replay-provider")
                .tag(ARGS_TAG, "fixture"),
        )
        .await
        .expect("create root");
    let task = transport
        .send("task.get", json!({ "id": "replay-root" }))
        .await
        .expect("task.get");
    let version = task.data["task"]["version"].as_i64().unwrap() as i32;
    process_task(
        registry.clone(),
        transport,
        "replay-root",
        version,
        "worker",
        60_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .expect("settle run");
    registry
}

#[tokio::test]
async fn replay_counts_every_provider_call() {
    let network = Arc::new(SpyNetwork {
        inner: Arc::new(LocalNetwork::new()),
        kinds: Mutex::new(Vec::new()),
    });
    let registry = settle_run(network.clone(), None).await;
    network.kinds.lock().expect("kinds").clear();

    let transport = Arc::new(Transport::new(network.clone(), "replay-provider"));
    let report = replay(transport, registry.as_ref(), "replay-root")
        .await
        .expect("replay");

    let replayed = network.kinds.lock().expect("kinds").clone();
    assert!(matches!(report.outcome, ReplayOutcome::Completed { .. }));
    assert!(report.provider_calls > 0);
    assert_eq!(report.provider_calls, replayed.len());
    assert!(
        replayed.iter().all(|kind| kind == "promise.get"),
        "{replayed:?}"
    );
}

#[tokio::test]
async fn replay_leaves_ambient_process_authority_available_to_workflow_code() {
    let key = "DURABLE_REPLAY_AMBIENT";
    std::env::set_var(key, "first");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let network = Arc::new(SpyNetwork {
        inner: Arc::new(LocalNetwork::new()),
        kinds: Mutex::new(Vec::new()),
    });
    let registry = settle_run(network.clone(), Some(seen.clone())).await;

    std::env::set_var(key, "second");
    let transport = Arc::new(Transport::new(network, "replay-provider"));
    let report = replay(transport, registry.as_ref(), "replay-root")
        .await
        .expect("replay");

    assert!(matches!(report.outcome, ReplayOutcome::Completed { .. }));
    assert_eq!(
        seen.lock().expect("seen").as_slice(),
        ["first", "second"],
        "replay reads the process environment, not a snapshot"
    );
    std::env::remove_var(key);
}

#[tokio::test]
async fn replay_does_not_sandbox_ambient_provider_calls() {
    let ambient_calls = Arc::new(Mutex::new(0_u64));
    let network = Arc::new(SpyNetwork {
        inner: Arc::new(LocalNetwork::new()),
        kinds: Mutex::new(Vec::new()),
    });
    let transport = Arc::new(Transport::new(network, "replay-provider"));
    let promises = PromiseClient::new(transport.clone());
    let mut registry = Registry::new();
    let ambient = {
        let ambient_calls = ambient_calls.clone();
        move || {
            *ambient_calls.lock().expect("ambient") += 1;
            "provider value"
        }
    };
    let ambient_for_wf = ambient.clone();
    registry.register("wf", move |_ctx, _args| {
        let ambient = ambient_for_wf.clone();
        async move {
            let value = ambient();
            codec::encode(&value)
        }
    });
    let registry = Arc::new(registry);
    promises
        .create(
            CreateOptions::new("replay-ambient-provider", i64::MAX)
                .param(codec::encode(&Vec::<Value>::new()).expect("args"))
                .tag("workflow:fn", "wf")
                .tag("workflow:target", "nats://workers.replay-provider")
                .tag(ARGS_TAG, "fixture"),
        )
        .await
        .expect("create root");
    let task = transport
        .send("task.get", json!({ "id": "replay-ambient-provider" }))
        .await
        .expect("task.get");
    let version = task.data["task"]["version"].as_i64().unwrap() as i32;
    process_task(
        registry.clone(),
        transport.clone(),
        "replay-ambient-provider",
        version,
        "worker",
        60_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .expect("settle run");
    assert_eq!(*ambient_calls.lock().expect("ambient"), 1);

    let report = replay(transport, registry.as_ref(), "replay-ambient-provider")
        .await
        .expect("replay");
    assert!(matches!(
        report.outcome,
        ReplayOutcome::Completed { ref value, .. } if codec::decode::<String>(value).expect("decode").as_deref() == Some("provider value")
    ));
    assert_eq!(*ambient_calls.lock().expect("ambient"), 2);
}
