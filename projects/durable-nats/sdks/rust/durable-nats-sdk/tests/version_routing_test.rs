use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::Stream;
use serde_json::{json, Value};

use durable_nats_sdk::client::{Client, ClientConfig, StartOptions};
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::context::{ChildOptions, Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, EffectsCache};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{
    versioned_queue_group, versioned_worker_subject, worker_subject, NatsNetwork, Network,
    NetworkConnectionState, Transport,
};
use durable_nats_sdk::promises::{Handle, PromiseClient};
use durable_nats_sdk::wire::{validate_function_version, Value as WireValue, VERSION};
use durable_nats_sdk::worker::{process_task, RegistrationOptions, Registry, Worker, WorkerConfig};

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

fn response(kind: &str, corr_id: &str, status: i32, data: Value) -> String {
    json!({
        "kind": kind,
        "head": {
            "corrId": corr_id,
            "status": status,
            "version": VERSION,
        },
        "data": data,
    })
    .to_string()
}

#[derive(Clone, Copy)]
enum AnnounceBehavior {
    Delegate,
    Succeed,
    Fail,
}

type SubscriptionLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

#[derive(Clone)]
struct RecordingNetwork {
    inner: Arc<dyn Network>,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
    subscriptions: SubscriptionLog,
    events: Arc<Mutex<Vec<String>>>,
    announce: AnnounceBehavior,
}

impl RecordingNetwork {
    fn new(inner: Arc<dyn Network>, announce: AnnounceBehavior) -> Self {
        Self {
            inner,
            requests: Arc::new(Mutex::new(Vec::new())),
            subscriptions: Arc::new(Mutex::new(Vec::new())),
            events: Arc::new(Mutex::new(Vec::new())),
            announce,
        }
    }

    fn requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Network for RecordingNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Value = serde_json::from_str(&request_json)?;
        let kind = request["kind"].as_str().unwrap_or("").to_owned();
        self.requests
            .lock()
            .unwrap()
            .push((kind.clone(), request["data"].clone()));
        self.events.lock().unwrap().push(format!("send:{kind}"));
        if kind == "worker.announce" {
            match self.announce {
                AnnounceBehavior::Fail => {
                    return Err(ClientError::Transient("announce unavailable".to_owned()));
                }
                AnnounceBehavior::Succeed => {
                    let corr_id = request["head"]["corrId"].as_str().unwrap_or("");
                    return Ok(response(
                        &kind,
                        corr_id,
                        200,
                        json!({"reoffered": 0, "truncated": false}),
                    ));
                }
                AnnounceBehavior::Delegate => {}
            }
        }
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<std::pin::Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.events
            .lock()
            .unwrap()
            .push(format!("subscribe:{subject}"));
        self.subscriptions
            .lock()
            .unwrap()
            .push((subject.to_owned(), None));
        self.inner.subscribe(subject).await
    }

    async fn queue_subscribe(
        &self,
        subject: &str,
        queue_group: &str,
    ) -> Result<std::pin::Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.events
            .lock()
            .unwrap()
            .push(format!("queue_subscribe:{subject}:{queue_group}"));
        self.subscriptions
            .lock()
            .unwrap()
            .push((subject.to_owned(), Some(queue_group.to_owned())));
        self.inner.queue_subscribe(subject, queue_group).await
    }

    async fn flush(&self) -> Result<()> {
        self.inner.flush().await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }

    fn connection_state(&self) -> NetworkConnectionState {
        self.inner.connection_state()
    }

    fn retry_accounting_capability(&self) -> Option<bool> {
        self.inner.retry_accounting_capability()
    }
}

#[test]
fn registration_validates_the_version_token_immediately() {
    for version in ["", "has.dot", "has space", "white\nspace", &"x".repeat(65)] {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut registry = Registry::new();
            registry.register_with_options(
                "work",
                |_ctx, _args| async { Ok(WireValue::default()) },
                RegistrationOptions::new().version(version),
            );
        }));
        assert!(result.is_err(), "version {version:?} was accepted");
    }

    for version in ["v1", "V2_x-1", &"a".repeat(64)] {
        let mut registry = Registry::new();
        registry.register_with_options(
            "work",
            |_ctx, _args| async { Ok(WireValue::default()) },
            RegistrationOptions::new().version(version),
        );
        assert!(validate_function_version(version).is_ok());
    }
}

#[tokio::test]
async fn registration_after_worker_start_is_rejected() {
    let mut registry = Registry::new();
    registry.register("work", |_ctx, _args| async { Ok(WireValue::default()) });
    let network = Arc::new(LocalNetwork::new());
    let transport = Arc::new(Transport::new(network.clone(), "g"));
    let worker = Worker::new(
        WorkerConfig::new("nats://unused", "g", "pid", 1_000),
        registry.clone(),
        transport,
        Arc::new(DependencyMap::new()),
    )
    .with_delivery_network(network);
    worker.start_until(std::future::ready(())).await.unwrap();

    let result = catch_unwind(AssertUnwindSafe(|| {
        registry.register("other", |_ctx, _args| async { Ok(WireValue::default()) });
    }));
    assert!(result.is_err(), "registration after start was accepted");
}

fn worker_with_registry(registry: Registry) -> Worker {
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "g"));
    Worker::new(
        WorkerConfig::new("nats://unused", "g", "pid", 1_000),
        registry,
        transport,
        Arc::new(DependencyMap::new()),
    )
}

#[test]
fn declaration_contains_legacy_and_every_version_in_stable_order() {
    let mut registry = Registry::new();
    registry.register("legacy", |_ctx, _args| async { Ok(WireValue::default()) });
    for (function, version) in [("charge", "v2"), ("charge", "v1"), ("notify", "v2")] {
        registry.register_with_options(
            function,
            |_ctx, _args| async { Ok(WireValue::default()) },
            RegistrationOptions::new().version(version),
        );
    }
    let worker = worker_with_registry(registry);
    let declaration = worker.worker_declaration().unwrap();
    let pairs: Vec<(String, Option<String>)> = declaration
        .into_iter()
        .map(|pair| (pair.function, pair.version))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("charge".to_owned(), Some("v1".to_owned())),
            ("charge".to_owned(), Some("v2".to_owned())),
            ("legacy".to_owned(), None),
            ("notify".to_owned(), Some("v2".to_owned())),
        ]
    );
}

#[tokio::test]
async fn declaration_bound_fails_worker_start_before_subscribing() {
    let mut registry = Registry::new();
    for index in 0..=durable_nats_sdk::wire::MAX_WORKER_DECLARATION_PAIRS {
        registry.register_with_options(
            "work",
            |_ctx, _args| async { Ok(WireValue::default()) },
            RegistrationOptions::new().version(format!("v{index}")),
        );
    }
    let worker = worker_with_registry(registry);
    assert!(worker.worker_declaration().is_err());
    let error = worker
        .start_until(std::future::ready(()))
        .await
        .expect_err("oversized declaration must fail start");
    assert!(error.to_string().contains("256"), "{error}");
}

#[test]
fn versioned_subjects_and_queue_groups_follow_the_engine_derivation() {
    assert_eq!(
        versioned_worker_subject("orders", "v2"),
        "workers.orders.v2"
    );
    assert_eq!(versioned_queue_group("charge", "v2"), "charge.v2");

    let long = "g".repeat(1_025);
    assert_eq!(
        versioned_worker_subject(&long, "v2"),
        format!("{}.v2", worker_subject(&long))
    );
    let reserved = "w1=short";
    assert_eq!(
        versioned_worker_subject(reserved, "v2"),
        format!("{}.v2", worker_subject(reserved))
    );
}

#[test]
fn version_only_worker_omits_the_legacy_subscription() {
    let mut registry = Registry::new();
    registry.register_with_options(
        "work",
        |_ctx, _args| async { Ok(WireValue::default()) },
        RegistrationOptions::new().version("v1"),
    );
    let worker = worker_with_registry(registry);
    let bindings = worker.subscription_bindings();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].subject, "workers.g.v1");
    assert_eq!(bindings[0].queue_group.as_deref(), Some("work.v1"));
}

#[test]
fn mixed_registry_keeps_legacy_fanout_and_versioned_queue_groups() {
    let mut registry = Registry::new();
    registry.register("legacy", |_ctx, _args| async { Ok(WireValue::default()) });
    registry.register_with_options(
        "work",
        |_ctx, _args| async { Ok(WireValue::default()) },
        RegistrationOptions::new().version("v1"),
    );
    let worker = worker_with_registry(registry);
    let bindings = worker.subscription_bindings();
    assert!(bindings
        .iter()
        .any(|binding| binding.subject == "workers.g" && binding.queue_group.is_none()));
    assert!(bindings.iter().any(|binding| {
        binding.subject == "workers.g.v1" && binding.queue_group.as_deref() == Some("work.v1")
    }));
}

#[tokio::test]
async fn version_mismatch_leaves_the_task_untouched_and_runs_nothing() {
    struct MismatchNetwork {
        calls: Mutex<Vec<String>>,
        requests: Mutex<Vec<Value>>,
        task: Value,
    }

    #[async_trait]
    impl Network for MismatchNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: Value = serde_json::from_str(&request_json)?;
            let kind = request["kind"].as_str().unwrap_or("").to_owned();
            self.calls.lock().unwrap().push(kind.clone());
            self.requests.lock().unwrap().push(request["data"].clone());
            let corr_id = request["head"]["corrId"].as_str().unwrap_or("");
            match kind.as_str() {
                "promise.get" => Ok(response(
                    &kind,
                    corr_id,
                    200,
                    json!({"promise": self.task.clone()}),
                )),
                "task.acquire" => Ok(response(
                    &kind,
                    corr_id,
                    409,
                    json!({
                        "code": "version_mismatch",
                        "reason": "version_mismatch",
                        "message": "worker does not serve the recorded function version"
                    }),
                )),
                _ => Ok(response(&kind, corr_id, 200, json!({}))),
            }
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> Result<std::pin::Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            Ok(Box::pin(futures::stream::pending()))
        }

        fn new_inbox(&self) -> String {
            "_INBOX.mismatch".to_owned()
        }
    }

    let handler_calls = Arc::new(AtomicUsize::new(0));
    let calls = handler_calls.clone();
    let mut registry = Registry::new();
    registry.register("legacy", |_ctx, _args| async { Ok(WireValue::default()) });
    registry.register_with_options(
        "work",
        move |_ctx, _args| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(WireValue::default())
            }
        },
        RegistrationOptions::new().version("v2"),
    );
    let task = json!({
        "id": "task",
        "state": "pending",
        "param": {},
        "value": {},
        "tags": {
            "workflow:fn": "work",
            "workflow:fn-version": "v2",
            "workflow:target": "nats://workers.g"
        },
        "timeoutAt": 1,
        "createdAt": 1
    });
    let network = Arc::new(MismatchNetwork {
        calls: Mutex::new(Vec::new()),
        requests: Mutex::new(Vec::new()),
        task,
    });
    let transport = Arc::new(Transport::new(network.clone(), "g"));
    process_task(
        Arc::new(registry),
        transport,
        "task",
        0,
        "pid",
        1_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .unwrap();

    assert_eq!(handler_calls.load(Ordering::SeqCst), 0);
    let calls = network.calls.lock().unwrap().clone();
    assert!(calls.iter().any(|kind| kind == "task.acquire"), "{calls:?}");
    assert!(
        !calls.iter().any(|kind| kind == "task.release"),
        "{calls:?}"
    );
    assert!(
        !calls.iter().any(|kind| kind == "task.fulfill"),
        "{calls:?}"
    );
    let requests = network.requests.lock().unwrap().clone();
    let acquire = requests
        .iter()
        .find(|data| {
            data.get("id").and_then(Value::as_str) == Some("task")
                && data.get("declaration").is_some()
        })
        .expect("task.acquire request");
    assert_eq!(
        acquire["declaration"],
        json!([
            {"function": "legacy"},
            {"function": "work", "version": "v2"}
        ]),
        "{acquire}"
    );
}

#[tokio::test]
async fn announce_is_sent_once_after_subscriptions_and_failure_does_not_stop_start() {
    for behavior in [AnnounceBehavior::Succeed, AnnounceBehavior::Fail] {
        let network = Arc::new(RecordingNetwork::new(
            Arc::new(LocalNetwork::new()),
            behavior,
        ));
        let mut registry = Registry::new();
        registry.register_with_options(
            "work",
            |_ctx, _args| async { Ok(WireValue::default()) },
            RegistrationOptions::new().version("v1"),
        );
        let worker = Worker::new(
            WorkerConfig::new("nats://unused", "g", "pid", 1_000),
            registry,
            Arc::new(Transport::new(network.clone(), "g")),
            Arc::new(DependencyMap::new()),
        )
        .with_delivery_network(network.clone());

        worker
            .start_until(std::future::ready(()))
            .await
            .expect("announce failure must not stop the worker");

        let events = network.events.lock().unwrap().clone();
        let subscribe = events
            .iter()
            .position(|event| event.starts_with("queue_subscribe:"))
            .expect("versioned subscription");
        let announce = events
            .iter()
            .position(|event| event == "send:worker.announce")
            .expect("announce sent");
        assert!(subscribe < announce, "{events:?}");
        assert_eq!(
            events
                .iter()
                .filter(|event| *event == "send:worker.announce")
                .count(),
            1,
            "{events:?}"
        );
    }
}

#[tokio::test]
async fn legacy_only_worker_acquires_without_a_declaration() {
    struct RecordingAcquire {
        requests: Mutex<Vec<(String, Value)>>,
        task: Value,
    }

    #[async_trait]
    impl Network for RecordingAcquire {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: Value = serde_json::from_str(&request_json)?;
            let kind = request["kind"].as_str().unwrap_or("").to_owned();
            self.requests
                .lock()
                .unwrap()
                .push((kind.clone(), request["data"].clone()));
            let corr_id = request["head"]["corrId"].as_str().unwrap_or("");
            match kind.as_str() {
                "promise.get" => Ok(response(
                    &kind,
                    corr_id,
                    200,
                    json!({"promise": self.task.clone()}),
                )),
                "task.acquire" => Ok(response(&kind, corr_id, 409, json!({}))),
                _ => Ok(response(&kind, corr_id, 200, json!({}))),
            }
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> Result<std::pin::Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            Ok(Box::pin(futures::stream::pending()))
        }

        fn new_inbox(&self) -> String {
            "_INBOX.legacy".to_owned()
        }
    }

    let mut registry = Registry::new();
    registry.register("work", |_ctx, _args| async { Ok(WireValue::default()) });
    let network = Arc::new(RecordingAcquire {
        requests: Mutex::new(Vec::new()),
        task: json!({
            "id": "task",
            "state": "pending",
            "param": {},
            "value": {},
            "tags": {"workflow:fn": "work", "workflow:target": "nats://workers.g"},
            "timeoutAt": 1,
            "createdAt": 1
        }),
    });
    let transport = Arc::new(Transport::new(network.clone(), "g"));
    let outcome = process_task(
        Arc::new(registry),
        transport,
        "task",
        0,
        "pid",
        1_000,
        Arc::new(DependencyMap::new()),
    )
    .await;
    assert!(
        matches!(outcome, Err(ClientError::ServerError { code: 409, .. })),
        "{outcome:?}"
    );

    let requests = network.requests.lock().unwrap().clone();
    let (_, acquire) = requests
        .iter()
        .find(|(kind, _)| kind == "task.acquire")
        .expect("task.acquire request");
    assert!(acquire.get("declaration").is_none(), "{acquire}");
}

#[tokio::test]
async fn legacy_only_worker_sends_no_announce() {
    let network = Arc::new(RecordingNetwork::new(
        Arc::new(LocalNetwork::new()),
        AnnounceBehavior::Succeed,
    ));
    let mut registry = Registry::new();
    registry.register("work", |_ctx, _args| async { Ok(WireValue::default()) });
    let worker = Worker::new(
        WorkerConfig::new("nats://unused", "g", "pid", 1_000),
        registry,
        Arc::new(Transport::new(network.clone(), "g")),
        Arc::new(DependencyMap::new()),
    )
    .with_delivery_network(network.clone());

    worker.start_until(std::future::ready(())).await.unwrap();

    assert!(!network
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|event| event == "send:worker.announce"));
}

#[tokio::test]
async fn start_paths_write_the_version_tag_only_when_requested() {
    let network = Arc::new(RecordingNetwork::new(
        Arc::new(LocalNetwork::new()),
        AnnounceBehavior::Delegate,
    ));
    let client = Client::with_network(
        ClientConfig::new("nats://unused", "http://unused").group("g"),
        network.clone(),
    );

    let _ = client
        .workflows()
        .start_with_options(
            "versioned",
            "work",
            &json!({"value": 1}),
            StartOptions::new().version("v1"),
        )
        .await
        .unwrap();
    let _ = client
        .workflows()
        .start("legacy", "work", &json!({"value": 2}))
        .await
        .unwrap();

    let requests = network.requests();
    let creates: Vec<&Value> = requests
        .iter()
        .filter(|(kind, _)| kind == "promise.create")
        .map(|(_, data)| data)
        .collect();
    assert_eq!(creates.len(), 2, "{creates:?}");
    let versioned = creates
        .iter()
        .find(|data| data["id"] == "versioned")
        .unwrap();
    assert_eq!(versioned["tags"]["workflow:fn-version"], "v1");
    let legacy = creates.iter().find(|data| data["id"] == "legacy").unwrap();
    assert!(legacy["tags"].get("workflow:fn-version").is_none());
}

#[tokio::test]
async fn connect_start_body_preserves_the_version_tag() {
    let body = durable_nats_sdk::connect_network::build_http_body(
        "promise.create",
        "origin",
        json!({
            "id": "run",
            "timeoutAt": 1,
            "param": {},
            "tags": {
                "workflow:fn": "work",
                "workflow:fn-version": "v2"
            }
        }),
    );
    assert_eq!(body["tags"]["workflow:fn-version"], "v2");
}

#[tokio::test]
async fn child_start_paths_write_the_version_and_use_the_exact_registration() {
    let network = Arc::new(RecordingNetwork::new(
        Arc::new(LocalNetwork::new()),
        AnnounceBehavior::Delegate,
    ));
    let transport = Arc::new(Transport::new(network.clone(), "g"));
    let legacy_calls = Arc::new(AtomicUsize::new(0));
    let versioned_calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let legacy_calls = legacy_calls.clone();
        registry.register("child", move |_ctx, _args| {
            let legacy_calls = legacy_calls.clone();
            async move {
                legacy_calls.fetch_add(1, Ordering::SeqCst);
                Ok(WireValue::default())
            }
        });
    }
    {
        let versioned_calls = versioned_calls.clone();
        registry.register_with_options(
            "child",
            move |_ctx, _args| {
                let versioned_calls = versioned_calls.clone();
                async move {
                    versioned_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(WireValue::default())
                }
            },
            RegistrationOptions::new().version("v2"),
        );
    }
    let ctx = Context::new(
        "parent",
        1,
        0,
        Arc::new(EffectsCache::new()),
        Arc::new(ChildIdSequencer::new()),
        Arc::new(registry),
        transport,
        Arc::new(DependencyMap::new()),
    )
    .with_worker_target(Some("nats://workers.g".to_owned()));

    let _ = ctx
        .step_with_options("child", vec![], ChildOptions::new().version("v2"))
        .await
        .unwrap();
    assert_eq!(versioned_calls.load(Ordering::SeqCst), 1);
    assert_eq!(legacy_calls.load(Ordering::SeqCst), 0);

    let requests = network.requests();
    let creates: Vec<&Value> = requests
        .iter()
        .filter(|(kind, _)| kind == "promise.create")
        .map(|(_, data)| data)
        .collect();
    assert!(creates
        .iter()
        .any(|data| data["tags"]["workflow:fn-version"] == "v2"));
    assert!(creates
        .iter()
        .all(|data| data["tags"].get("workflow:fn-version").is_some()));
}

#[tokio::test]
async fn detached_child_version_is_explicit_and_unversioned_child_has_no_tag() {
    let network = Arc::new(RecordingNetwork::new(
        Arc::new(LocalNetwork::new()),
        AnnounceBehavior::Delegate,
    ));
    let transport = Arc::new(Transport::new(network.clone(), "g"));
    let ctx = Context::new(
        "parent",
        1,
        0,
        Arc::new(EffectsCache::new()),
        Arc::new(ChildIdSequencer::new()),
        Arc::new(Registry::new()),
        transport,
        Arc::new(DependencyMap::new()),
    );

    let _ = ctx
        .detached_with_options("child", vec![], ChildOptions::new().version("v3"))
        .await
        .unwrap();
    let _ = ctx.detached("child", vec![]).await.unwrap();

    let requests = network.requests();
    let creates: Vec<&Value> = requests
        .iter()
        .filter(|(kind, _)| kind == "promise.create")
        .map(|(_, data)| data)
        .collect();
    assert_eq!(creates.len(), 2, "{creates:?}");
    assert_eq!(creates[0]["tags"]["workflow:fn-version"], "v3");
    assert!(creates[1]["tags"].get("workflow:fn-version").is_none());
}

#[test]
fn version_mismatch_is_recognized_in_nats_and_connect_error_shapes() {
    let nats = ClientError::ServerReply {
        code: 409,
        message: "worker does not serve the recorded function version".to_owned(),
        data: json!({"code": "version_mismatch", "reason": "version_mismatch"}),
    };
    assert!(nats.is_version_mismatch());

    let reason_only = ClientError::ServerReply {
        code: 409,
        message: "conflict".to_owned(),
        data: json!({"reason": "version_mismatch"}),
    };
    assert!(reason_only.is_version_mismatch());

    let wrong_status = ClientError::ServerReply {
        code: 400,
        message: "bad request".to_owned(),
        data: json!({"code": "version_mismatch", "reason": "version_mismatch"}),
    };
    assert!(!wrong_status.is_version_mismatch());

    let wrong_reason = ClientError::ServerReply {
        code: 409,
        message: "conflict".to_owned(),
        data: json!({"code": "other", "reason": "other"}),
    };
    assert!(!wrong_reason.is_version_mismatch());

    let body = durable_nats_sdk::connect_network::reconstruct_response(
        "task.acquire",
        "corr",
        409,
        json!({
            "code": "already_exists",
            "message": "task.acquire failed: version_mismatch: worker does not serve the recorded function version"
        }),
    );
    let data = body["data"].clone();
    assert_eq!(data["reason"], "version_mismatch");
}

#[tokio::test]
async fn connect_version_mismatch_is_recognized_by_the_transport() {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let body = json!({
            "code": "already_exists",
            "message": "task.acquire failed: version_mismatch: worker does not serve the recorded function version"
        })
        .to_string();
        let response = format!(
            "HTTP/1.1 409 Conflict\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });

    let network = Arc::new(ConnectNetwork::new(
        "nats://unused",
        "g",
        format!("http://{address}"),
    ));
    let transport = Transport::new(network, "g");
    let error = transport
        .send(
            "task.acquire",
            json!({"id": "task", "version": 0, "pid": "pid", "ttl": 1_000}),
        )
        .await
        .expect_err("409 should be an error");
    assert!(error.is_version_mismatch(), "{error:?}");
    server.await.unwrap();
}

#[allow(dead_code)]
fn assert_nats_network_is_object_safe(network: Arc<NatsNetwork>) -> Arc<dyn Network> {
    network
}

#[allow(dead_code)]
fn assert_promise_client_is_used(client: PromiseClient) -> PromiseClient {
    client
}

struct RunningWorker {
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<Result<()>>,
}

impl RunningWorker {
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let joined = tokio::time::timeout(Duration::from_secs(10), &mut self.handle)
            .await
            .expect("worker did not stop");
        match joined {
            Ok(Ok(())) => {}
            Ok(Err(error)) => panic!("worker failed: {error}"),
            Err(error) => panic!("worker task failed: {error}"),
        }
    }
}

fn register_work_version(
    version: Option<&'static str>,
    ledger: Arc<Mutex<Vec<&'static str>>>,
    label: &'static str,
) -> impl FnOnce(&mut Client) {
    move |client| {
        let ledger = ledger.clone();
        let handler = move |_ctx: Context, _args: Vec<WireValue>| {
            let ledger = ledger.clone();
            async move {
                ledger.lock().unwrap().push(label);
                Ok(WireValue::default())
            }
        };
        match version {
            Some(version) => client.register_with_options(
                "work",
                handler,
                RegistrationOptions::new().version(version),
            ),
            None => client.register("work", handler),
        }
    }
}

fn register_root_v1(
    ledger: Arc<Mutex<Vec<&'static str>>>,
    child_version: Option<&'static str>,
) -> impl FnOnce(&mut Client) {
    move |client| {
        let ledger = ledger.clone();
        client.register_with_options(
            "work",
            move |ctx, _args| {
                let ledger = ledger.clone();
                async move {
                    ledger.lock().unwrap().push("v1-start");
                    match child_version {
                        Some(version) => {
                            ctx.step_with_options(
                                "child",
                                vec![],
                                ChildOptions::new().version(version),
                            )
                            .await?;
                        }
                        None => {
                            ctx.external("approval").await?;
                            ledger.lock().unwrap().push("v1-resume");
                        }
                    }
                    Ok(WireValue::default())
                }
            },
            RegistrationOptions::new().version("v1"),
        );
    }
}

async fn spawn_worker(
    nats_url: &str,
    http_url: &str,
    group: &str,
    pid: &str,
    connect: bool,
    register: impl FnOnce(&mut Client) + Send + 'static,
) -> RunningWorker {
    let config = ClientConfig::new(nats_url, http_url).group(group).pid(pid);
    let mut client = if connect {
        Client::connect(config).await.unwrap()
    } else {
        let network = Arc::new(NatsNetwork::connect(nats_url, group).await.unwrap());
        Client::with_network(config, network)
    };
    register(&mut client);
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        client
            .start_until(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    RunningWorker {
        shutdown: Some(shutdown),
        handle,
    }
}

async fn spawn_worker_with_network(
    group: &str,
    pid: &str,
    network: Arc<dyn Network>,
    register: impl FnOnce(&mut Client) + Send + 'static,
) -> RunningWorker {
    let mut client = Client::with_network(
        ClientConfig::new("nats://unused", "http://unused")
            .group(group)
            .pid(pid),
        network,
    );
    register(&mut client);
    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        client
            .start_until(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    RunningWorker {
        shutdown: Some(shutdown),
        handle,
    }
}

async fn start_run(
    nats_url: &str,
    http_url: &str,
    group: &str,
    id: &str,
    function: &str,
    version: Option<&str>,
    connect: bool,
) -> Handle {
    let config = ClientConfig::new(nats_url, http_url).group(group);
    let client = if connect {
        Client::connect(config).await.unwrap()
    } else {
        let network = Arc::new(NatsNetwork::connect(nats_url, group).await.unwrap());
        Client::with_network(config, network)
    };
    let args = json!({});
    match version {
        Some(version) => client
            .workflows()
            .start_with_options(id, function, &args, StartOptions::new().version(version))
            .await
            .unwrap(),
        None => client.workflows().start(id, function, &args).await.unwrap(),
    }
}

async fn transport_for(
    nats_url: &str,
    http_url: &str,
    group: &str,
    connect: bool,
) -> Arc<Transport> {
    if connect {
        Arc::new(Transport::new(
            Arc::new(ConnectNetwork::new(nats_url, group, http_url)),
            group,
        ))
    } else {
        Arc::new(Transport::new(
            Arc::new(NatsNetwork::connect(nats_url, group).await.unwrap()),
            group,
        ))
    }
}

async fn settle_external(nats_url: &str, http_url: &str, group: &str, id: &str, connect: bool) {
    let transport = transport_for(nats_url, http_url, group, connect).await;
    PromiseClient::new(transport)
        .resolve(id, WireValue::default())
        .await
        .unwrap();
}

async fn wait_for_task_where(
    nats_url: &str,
    group: &str,
    id: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    let transport = transport_for(nats_url, "http://unused", group, false).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(response) = transport.send("task.get", json!({"id": id})).await {
            let task = response.data["task"].clone();
            if predicate(&task) {
                return task;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("task {id} did not reach the expected state");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn mixed_fleet_resume_scenario(connect: bool) {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    let group = if connect {
        "version-resume-connect"
    } else {
        "version-resume-nats"
    };
    let ledger = Arc::new(Mutex::new(Vec::new()));

    let first = spawn_worker(
        &nats_url,
        &http_url,
        group,
        "resume-v1-first",
        connect,
        register_root_v1(ledger.clone(), None),
    )
    .await;
    let root = start_run(
        &nats_url,
        &http_url,
        group,
        "root",
        "work",
        Some("v1"),
        connect,
    )
    .await;
    wait_for_task_where(&nats_url, group, "root", |task| {
        task["state"] == "suspended"
    })
    .await;
    first.stop().await;

    let v1 = spawn_worker(
        &nats_url,
        &http_url,
        group,
        "resume-v1-second",
        connect,
        register_root_v1(ledger.clone(), None),
    )
    .await;
    let v2 = spawn_worker(
        &nats_url,
        &http_url,
        group,
        "resume-v2-only",
        connect,
        register_work_version(Some("v2"), ledger.clone(), "v2"),
    )
    .await;
    settle_external(&nats_url, &http_url, group, "approval", connect).await;

    tokio::time::timeout(Duration::from_secs(20), root.await_result())
        .await
        .expect("root did not resolve")
        .expect("root failed");
    let entries = ledger.lock().unwrap().clone();
    assert_eq!(
        entries
            .iter()
            .filter(|entry| **entry == "v1-resume")
            .count(),
        1,
        "{entries:?}"
    );
    assert!(!entries.contains(&"v2"), "{entries:?}");

    v1.stop().await;
    v2.stop().await;
    live.close().await.expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn versioned_resume_runs_once_on_v1_in_a_mixed_fleet_over_nats() {
    mixed_fleet_resume_scenario(false).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn versioned_resume_runs_once_on_v1_in_a_mixed_fleet_over_connect() {
    mixed_fleet_resume_scenario(true).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn versioned_child_parks_until_v2_announce_wakes_it() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    let group = "version-child-park";
    let root_ledger = Arc::new(Mutex::new(Vec::new()));
    let child_ledger = Arc::new(Mutex::new(Vec::new()));
    let child_done = Arc::new(tokio::sync::Notify::new());

    let v1 = spawn_worker(
        &nats_url,
        &http_url,
        group,
        "child-v1",
        false,
        register_root_v1(root_ledger.clone(), Some("v2")),
    )
    .await;
    let root = start_run(
        &nats_url,
        &http_url,
        group,
        "root",
        "work",
        Some("v1"),
        false,
    )
    .await;

    let child_id = "root/0";
    let parked = wait_for_task_where(&nats_url, group, child_id, |task| {
        task["parked"]["reason"] == "version_unavailable"
    })
    .await;
    assert_eq!(parked["state"], "pending", "{parked}");
    assert_eq!(parked["version"], 0, "{parked}");
    assert!(parked.get("attempt").is_none(), "{parked}");
    assert_eq!(parked["parked"]["function"], "child", "{parked}");
    assert_eq!(parked["parked"]["version"], "v2", "{parked}");
    assert_eq!(
        parked["parked"]["subject"],
        format!("nats://workers.{group}.v2"),
        "{parked}"
    );

    let started = tokio::time::Instant::now();
    let child_ledger_for_worker = child_ledger.clone();
    let done = child_done.clone();
    let v2 = spawn_worker(
        &nats_url,
        &http_url,
        group,
        "child-v2",
        false,
        move |client| {
            let ledger = child_ledger_for_worker.clone();
            let done = done.clone();
            client.register_with_options(
                "child",
                move |_ctx, _args| {
                    let ledger = ledger.clone();
                    let done = done.clone();
                    async move {
                        ledger.lock().unwrap().push("v2-child");
                        done.notify_one();
                        Ok(WireValue::default())
                    }
                },
                RegistrationOptions::new().version("v2"),
            );
        },
    )
    .await;

    tokio::time::timeout(Duration::from_secs(10), child_done.notified())
        .await
        .expect("announce did not wake the v2 child before the backstop");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "wake took {:?}",
        started.elapsed()
    );
    tokio::time::timeout(Duration::from_secs(20), root.await_result())
        .await
        .expect("root did not resolve after child wake")
        .expect("root failed");
    assert_eq!(child_ledger.lock().unwrap().as_slice(), &["v2-child"]);
    let child = wait_for_task_where(&nats_url, group, child_id, |task| {
        task["state"] == "fulfilled"
    })
    .await;
    assert_eq!(child["state"], "fulfilled", "{child}");

    v1.stop().await;
    v2.stop().await;
    live.close().await.expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn incompatible_version_worker_does_not_consume_the_task() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    let group = "version-incompatible";
    let v2_calls = Arc::new(AtomicUsize::new(0));
    let v2_ledger = Arc::new(Mutex::new(Vec::new()));

    let v2 = spawn_worker(&nats_url, &http_url, group, "incompatible-v2", false, {
        let v2_calls = v2_calls.clone();
        let v2_ledger = v2_ledger.clone();
        move |client| {
            let calls = v2_calls.clone();
            let ledger = v2_ledger.clone();
            client.register_with_options(
                "work",
                move |_ctx, _args| {
                    let calls = calls.clone();
                    let ledger = ledger.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        ledger.lock().unwrap().push("v2");
                        Ok(WireValue::default())
                    }
                },
                RegistrationOptions::new().version("v2"),
            );
        }
    })
    .await;

    let root = start_run(
        &nats_url,
        &http_url,
        group,
        "root",
        "work",
        Some("v1"),
        false,
    )
    .await;
    let pending = wait_for_task_where(&nats_url, group, "root", |task| {
        task["parked"]["reason"] == "version_unavailable"
    })
    .await;
    assert_eq!(pending["state"], "pending", "{pending}");
    assert_eq!(pending["version"], 0, "{pending}");
    assert!(pending.get("attempt").is_none(), "{pending}");
    assert_eq!(v2_calls.load(Ordering::SeqCst), 0);
    assert!(v2_ledger.lock().unwrap().is_empty());

    let v1 = spawn_worker(
        &nats_url,
        &http_url,
        group,
        "incompatible-v1",
        false,
        register_work_version(Some("v1"), v2_ledger.clone(), "v1"),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(20), root.await_result())
        .await
        .expect("v1 did not complete the task")
        .expect("root failed");
    assert_eq!(v2_calls.load(Ordering::SeqCst), 0);
    assert_eq!(v2_ledger.lock().unwrap().as_slice(), &["v1"]);

    v1.stop().await;
    v2.stop().await;
    live.close().await.expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn legacy_worker_completes_untagged_and_versioned_run_never_reaches_it() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    let group = "version-legacy";
    let legacy_ledger = Arc::new(Mutex::new(Vec::new()));
    let version_ledger = Arc::new(Mutex::new(Vec::new()));

    let legacy = spawn_worker(
        &nats_url,
        &http_url,
        group,
        "legacy-worker",
        false,
        register_work_version(None, legacy_ledger.clone(), "legacy"),
    )
    .await;
    let versioned = spawn_worker(
        &nats_url,
        &http_url,
        group,
        "versioned-worker",
        false,
        register_work_version(Some("v1"), version_ledger.clone(), "v1"),
    )
    .await;

    let untagged = start_run(&nats_url, &http_url, group, "legacy", "work", None, false).await;
    tokio::time::timeout(Duration::from_secs(20), untagged.await_result())
        .await
        .expect("legacy run did not resolve")
        .expect("legacy run failed");
    assert_eq!(legacy_ledger.lock().unwrap().as_slice(), &["legacy"]);
    assert!(version_ledger.lock().unwrap().is_empty());

    let versioned_run = start_run(
        &nats_url,
        &http_url,
        group,
        "versioned",
        "work",
        Some("v1"),
        false,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(20), versioned_run.await_result())
        .await
        .expect("versioned run did not resolve")
        .expect("versioned run failed");
    assert_eq!(legacy_ledger.lock().unwrap().as_slice(), &["legacy"]);
    assert_eq!(version_ledger.lock().unwrap().as_slice(), &["v1"]);

    legacy.stop().await;
    versioned.stop().await;
    live.close().await.expect("live harness cleanup");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn version_only_worker_never_subscribes_legacy_subject() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();
    let group = "version-only-subscription";
    let ledger = Arc::new(Mutex::new(Vec::new()));
    let nats = Arc::new(NatsNetwork::connect(&nats_url, group).await.unwrap());
    let recording = Arc::new(RecordingNetwork::new(nats, AnnounceBehavior::Delegate));

    let versioned = spawn_worker_with_network(
        group,
        "version-only",
        recording.clone(),
        register_work_version(Some("v1"), ledger.clone(), "v1"),
    )
    .await;

    let subscriptions = recording.subscriptions.lock().unwrap().clone();
    assert_eq!(subscriptions.len(), 1, "{subscriptions:?}");
    assert_eq!(subscriptions[0].0, format!("workers.{group}.v1"));
    assert_eq!(subscriptions[0].1.as_deref(), Some("work.v1"));
    assert!(!subscriptions
        .iter()
        .any(|(subject, _)| subject == &format!("workers.{group}")));

    let untagged = start_run(&nats_url, &http_url, group, "legacy", "work", None, false).await;
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert!(ledger.lock().unwrap().is_empty());
    let pending = wait_for_task_where(&nats_url, group, "legacy", |task| {
        task["state"] == "pending"
    })
    .await;
    assert_eq!(pending["version"], 0, "{pending}");

    let legacy = spawn_worker(
        &nats_url,
        &http_url,
        group,
        "legacy-cleanup",
        false,
        register_work_version(None, Arc::new(Mutex::new(Vec::new())), "legacy"),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(20), untagged.await_result())
        .await
        .expect("legacy cleanup did not resolve")
        .expect("legacy run failed");

    versioned.stop().await;
    legacy.stop().await;
    live.close().await.expect("live harness cleanup");
}
