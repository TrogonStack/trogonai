//! Run-wide retry accounting: policy identity, wire validation, local
//! emulation, capability fallback, and worker replacement.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::connect_network::{build_http_body, build_response_data};
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::{LocalCapability, LocalNetwork, MockClock};
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::promises::{
    task_acquire, task_release_with_retry, CreateOptions, PromiseClient,
};
use durable_nats_sdk::retry::{
    classify_retry_failure, retry_after_ms, FailedAttempts, RetryAttemptScope, RetryPolicy,
};
use durable_nats_sdk::wire::{
    RetryFailureClass, RetryPolicyId, Task, TaskReleaseData, TaskRetryDecision, Value, VERSION,
};
use durable_nats_sdk::worker::{process_task, Registry};
use futures::Stream;
use serde_json::{json, Value as Json};

const TARGET: &str = "nats://workers.test";

fn policy(max_attempts: u32) -> RetryPolicy {
    RetryPolicy {
        max_attempts,
        base_delay_ms: 0,
        max_delay_ms: 0,
        multiplier: 1.0,
        policy_id: None,
    }
}

fn transport(network: Arc<dyn Network>) -> Arc<Transport> {
    Arc::new(Transport::new(network, "retry-accounting-test"))
}

async fn create_task(transport: &Arc<Transport>, id: &str, function: &str) {
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new(id, i64::MAX)
                .tag("workflow:target", TARGET)
                .tag("workflow:fn", function),
        )
        .await
        .expect("create task");
}

async fn task_json(transport: &Arc<Transport>, id: &str) -> Json {
    let response = transport
        .send("task.get", json!({ "id": id }))
        .await
        .expect("task.get");
    response.data["task"].clone()
}

async fn task_version(transport: &Arc<Transport>, id: &str) -> i32 {
    task_json(transport, id).await["version"].as_i64().unwrap() as i32
}

fn decision(policy: &RetryPolicy, class: RetryFailureClass) -> TaskRetryDecision {
    TaskRetryDecision::new(policy.resolve_policy_id().expect("policy id"), class, 0)
        .expect("valid decision")
}

#[test]
fn retry_policy_identity_is_stable_and_config_bound() {
    let base = policy(3);
    assert_eq!(
        base.resolve_policy_id().unwrap(),
        policy(3).resolve_policy_id().unwrap()
    );
    assert_ne!(
        base.resolve_policy_id().unwrap(),
        policy(4).resolve_policy_id().unwrap()
    );
    for changed in [
        RetryPolicy {
            base_delay_ms: 1,
            ..policy(3)
        },
        RetryPolicy {
            max_delay_ms: 1,
            ..policy(3)
        },
        RetryPolicy {
            multiplier: 2.0,
            ..policy(3)
        },
    ] {
        assert_ne!(
            base.resolve_policy_id().unwrap(),
            changed.resolve_policy_id().unwrap()
        );
    }

    let explicit = policy(3).with_policy_id("charge-v2");
    assert_eq!(explicit.resolve_policy_id().unwrap().as_str(), "charge-v2");
}

#[test]
fn retry_policy_identity_rejects_invalid_explicit_ids() {
    for invalid in ["", "a".repeat(257).as_str(), "bad\0id"] {
        let policy = policy(3).with_policy_id(invalid);
        assert!(policy.resolve_policy_id().is_err(), "{invalid:?}");
    }
}

#[test]
fn retry_failure_classes_cover_sdk_failures() {
    assert_eq!(
        classify_retry_failure(&ClientError::Rejected("no".to_owned())),
        RetryFailureClass::Business
    );
    assert_eq!(
        classify_retry_failure(&ClientError::ServerError {
            code: 503,
            message: "down".to_owned()
        }),
        RetryFailureClass::Infrastructure
    );
    assert_eq!(
        classify_retry_failure(&ClientError::LeaseLost(
            durable_nats_sdk::promises::TaskLease::new("t", 1)
        )),
        RetryFailureClass::LeaseLoss
    );
    assert_eq!(
        classify_retry_failure(&ClientError::AwaitTimeout),
        RetryFailureClass::Timeout
    );
    assert_eq!(
        classify_retry_failure(&ClientError::RequestTimeout { millis: 1 }),
        RetryFailureClass::Timeout
    );
    assert_eq!(
        classify_retry_failure(&ClientError::PromiseTimedOut { id: "p".to_owned() }),
        RetryFailureClass::Timeout
    );
    assert_eq!(
        classify_retry_failure(&ClientError::Interrupted {
            child_id: "c".to_owned()
        }),
        RetryFailureClass::UnknownProviderOutcome
    );
    assert_eq!(
        classify_retry_failure(&ClientError::RunCanceled {
            id: "r".to_owned(),
            version: 1
        }),
        RetryFailureClass::Cancellation
    );
    assert_eq!(
        classify_retry_failure(&ClientError::ParentCanceled {
            parent_id: "r".to_owned()
        }),
        RetryFailureClass::Cancellation
    );
}

#[test]
fn retry_after_is_clamped_to_the_engine_window() {
    assert_eq!(retry_after_ms(Duration::ZERO), 0);
    assert_eq!(retry_after_ms(Duration::from_millis(1)), 1);
    assert_eq!(
        retry_after_ms(Duration::from_millis(31_536_000_001)),
        31_536_000_000
    );
    assert_eq!(retry_after_ms(Duration::MAX), 31_536_000_000);
}

#[test]
fn task_retry_record_vectors_match_the_rust_reader() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../conformance/wire_vectors.json");
    let fixture: Json = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();

    let mut seen = 0;
    for case in fixture["recordVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        if !id.starts_with("task-retry-") {
            continue;
        }
        seen += 1;
        let decoded = serde_json::from_value::<Task>(case["json"].clone());
        if case["engine"]["action"] == "reject" {
            assert!(decoded.is_err(), "{id}");
            continue;
        }
        let task = decoded.unwrap();
        let encoded = serde_json::to_value(&task).unwrap();
        for field in ["attemptCount", "policyId", "failureClass", "nextRetryAt"] {
            if case["json"][field].is_null() {
                assert!(encoded.get(field).is_none(), "{id} {field}");
            } else {
                assert_eq!(encoded.get(field), case["json"].get(field), "{id} {field}");
            }
        }
    }
    assert!(seen >= 6, "retry record vectors were not loaded");
}

#[test]
fn retry_decision_vectors_match_the_rust_reader_and_encoder() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../conformance/wire_vectors.json");
    let fixture: Json = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();

    let mut seen = 0;
    for case in fixture["retryDecisionVectors"].as_array().unwrap() {
        seen += 1;
        let id = case["id"].as_str().unwrap();
        let decoded = serde_json::from_value::<TaskReleaseData>(case["json"].clone());
        if case["engine"]["action"] == "reject" {
            assert!(decoded.is_err(), "{id}");
            continue;
        }
        let release = decoded.unwrap();
        assert_eq!(
            serde_json::to_value(&release).unwrap(),
            case["json"],
            "{id}"
        );
    }
    assert!(seen >= 9, "retry decision vectors were not loaded");
}

#[test]
fn connect_retry_envelope_fields_are_normalized_and_encoded() {
    let data = build_response_data(
        "task.acquire",
        "corr",
        &json!({ "task": {
            "id": "t",
            "state": "acquired",
            "version": 1,
            "resumes": [],
            "ttl": "5000",
            "attempt": "2",
            "attemptCount": "1",
            "policyId": "policy-a",
            "failureClass": "business",
            "nextRetryAt": "1700000005000"
        }}),
    );
    let task: Task = serde_json::from_value(data["task"].clone()).unwrap();
    assert_eq!(task.attempt_count, Some(1));
    assert_eq!(task.next_retry_at, Some(1_700_000_005_000));

    let body = build_http_body(
        "task.release",
        "origin",
        json!({
            "id": "t",
            "version": 1,
            "retry": {
                "policyId": "policy-a",
                "failureClass": "business",
                "retryAfter": 25
            }
        }),
    );
    assert_eq!(
        body["retry"],
        json!({ "policyId": "policy-a", "failureClass": "business", "retryAfter": 25 })
    );
    let plain = build_http_body("task.release", "origin", json!({ "id": "t", "version": 1 }));
    assert!(plain.get("retry").is_none());
}

#[test]
fn local_retry_accounting_is_opt_in() {
    let local = LocalNetwork::new();
    assert!(!local.capabilities().task_retry_accounting);
    assert!(!local
        .capabilities()
        .supports(LocalCapability::TaskRetryAccounting));
    assert!(LocalCapability::ALL.contains(&LocalCapability::TaskRetryAccounting));

    let enabled = LocalNetwork::new().with_retry_accounting(true);
    assert!(enabled.capabilities().task_retry_accounting);
    assert!(enabled
        .capabilities()
        .supports(LocalCapability::TaskRetryAccounting));
}

#[tokio::test]
async fn local_retry_envelope_is_exposed_and_mismatch_is_typed() {
    let network = Arc::new(LocalNetwork::new().with_retry_accounting(true));
    let transport = transport(network.clone());
    create_task(&transport, "local-retry", "wf").await;
    let version = task_version(&transport, "local-retry").await;
    let policy = policy(3);
    let (acquired, _) = task_acquire(&transport, "local-retry", version, "worker-a", 30_000)
        .await
        .unwrap();
    assert_eq!(acquired.attempt_count, None);

    task_release_with_retry(
        &transport,
        "local-retry",
        acquired.version,
        Some(decision(&policy, RetryFailureClass::Business)),
    )
    .await
    .unwrap();

    let stored = task_json(&transport, "local-retry").await;
    assert_eq!(stored["attemptCount"], 1);
    assert_eq!(
        stored["policyId"],
        policy.resolve_policy_id().unwrap().as_str()
    );
    assert_eq!(stored["failureClass"], "business");

    let version = stored["version"].as_i64().unwrap() as i32;
    let (acquired, _) = task_acquire(&transport, "local-retry", version, "worker-b", 30_000)
        .await
        .unwrap();
    let error = task_release_with_retry(
        &transport,
        "local-retry",
        acquired.version,
        Some(decision(&self::policy(4), RetryFailureClass::Business)),
    )
    .await
    .expect_err("different policy must be rejected");
    assert!(matches!(
        error,
        ClientError::RetryPolicyMismatch {
            ref expected_policy_id,
            ref provided_policy_id,
            ..
        } if expected_policy_id.as_deref() == Some(policy.resolve_policy_id().unwrap().as_str())
            && provided_policy_id.as_deref()
                == Some(self::policy(4).resolve_policy_id().unwrap().as_str())
    ));
    assert_eq!(
        task_json(&transport, "local-retry").await["attemptCount"],
        1
    );
}

#[tokio::test]
async fn local_retry_is_not_acquirable_before_its_due_time() {
    let (clock, handle) = MockClock::new(1_000);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)).with_retry_accounting(true));
    let transport = transport(network);
    create_task(&transport, "due-retry", "wf").await;
    let version = task_version(&transport, "due-retry").await;
    let (acquired, _) = task_acquire(&transport, "due-retry", version, "worker-a", 30_000)
        .await
        .unwrap();
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 5_000,
        max_delay_ms: 5_000,
        multiplier: 1.0,
        policy_id: None,
    };
    let retry = TaskRetryDecision::new(
        policy.resolve_policy_id().unwrap(),
        RetryFailureClass::Business,
        5_000,
    )
    .unwrap();
    task_release_with_retry(&transport, "due-retry", acquired.version, Some(retry))
        .await
        .unwrap();

    let early = task_acquire(
        &transport,
        "due-retry",
        acquired.version,
        "worker-b",
        30_000,
    )
    .await
    .expect_err("retry must not be due");
    assert!(matches!(early, ClientError::ServerError { code: 409, .. }));

    handle.advance_to_ms(6_000);
    let due = task_acquire(
        &transport,
        "due-retry",
        acquired.version,
        "worker-b",
        30_000,
    )
    .await
    .expect("retry is due");
    assert_eq!(due.0.attempt_count, Some(1));
}

#[tokio::test]
async fn local_retry_queue_guards_cover_state_dedupe_and_unscheduled_tasks() {
    let (clock, handle) = MockClock::new(1_000);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)).with_retry_accounting(true));
    let transport = transport(network.clone());
    let retry_policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 5_000,
        max_delay_ms: 5_000,
        multiplier: 1.0,
        policy_id: None,
    };
    let retry = TaskRetryDecision::new(
        retry_policy.resolve_policy_id().unwrap(),
        RetryFailureClass::Business,
        5_000,
    )
    .unwrap();

    create_task(&transport, "plain-pending", "wf").await;
    let _ = network.__drain_execute_queue_for_test().await;
    let _ = task_json(&transport, "plain-pending").await;
    assert_eq!(
        network.__drain_execute_queue_for_test().await,
        0,
        "a pending task without a retry envelope must not be queued by the retry timer"
    );

    create_task(&transport, "future-retry", "wf").await;
    let _ = network.__drain_execute_queue_for_test().await;
    let version = task_version(&transport, "future-retry").await;
    let (acquired, _) = task_acquire(&transport, "future-retry", version, "worker-a", 30_000)
        .await
        .unwrap();
    task_release_with_retry(
        &transport,
        "future-retry",
        acquired.version,
        Some(retry.clone()),
    )
    .await
    .unwrap();
    let _ = task_json(&transport, "future-retry").await;
    assert_eq!(
        network.__drain_execute_queue_for_test().await,
        0,
        "a future retry must not queue early"
    );

    handle.advance_to_ms(6_000);
    let _ = task_json(&transport, "future-retry").await;
    assert_eq!(network.__drain_execute_queue_for_test().await, 1);
    let _ = task_json(&transport, "future-retry").await;
    assert_eq!(
        network.__drain_execute_queue_for_test().await,
        0,
        "a due retry must queue once"
    );

    create_task(&transport, "fulfilled-retry", "wf").await;
    let _ = network.__drain_execute_queue_for_test().await;
    let version = task_version(&transport, "fulfilled-retry").await;
    let (acquired, _) = task_acquire(&transport, "fulfilled-retry", version, "worker-a", 30_000)
        .await
        .unwrap();
    task_release_with_retry(&transport, "fulfilled-retry", acquired.version, Some(retry))
        .await
        .unwrap();
    PromiseClient::new(transport.clone())
        .resolve("fulfilled-retry", Value::default())
        .await
        .unwrap();
    handle.advance_to_ms(11_000);
    let _ = task_json(&transport, "fulfilled-retry").await;
    assert_eq!(
        network.__drain_execute_queue_for_test().await,
        0,
        "a fulfilled task must not be queued by the retry timer"
    );
}

struct RecordingNetwork {
    inner: Arc<dyn Network>,
    retry_accounting: bool,
    releases: Arc<Mutex<Vec<Json>>>,
}

#[async_trait]
impl Network for RecordingNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        if request["kind"] == "task.release" {
            self.releases.lock().unwrap().push(request["data"].clone());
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

    fn retry_accounting_capability(&self) -> Option<bool> {
        Some(self.retry_accounting)
    }
}

fn recording_network(
    retry_accounting: bool,
) -> (Arc<RecordingNetwork>, Arc<Transport>, Arc<Mutex<Vec<Json>>>) {
    let releases = Arc::new(Mutex::new(Vec::new()));
    let network = Arc::new(RecordingNetwork {
        inner: Arc::new(LocalNetwork::new().with_retry_accounting(retry_accounting)),
        retry_accounting,
        releases: releases.clone(),
    });
    let transport = transport(network.clone());
    (network, transport, releases)
}

async fn run_once(transport: &Arc<Transport>, registry: &Arc<Registry>, id: &str) {
    let version = task_version(transport, id).await;
    process_task(
        registry.clone(),
        transport.clone(),
        id,
        version,
        "worker",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .expect("process task");
}

#[tokio::test]
async fn run_wide_worker_commits_decisions_and_exhausts_at_max_attempts() {
    let (_network, transport, releases) = recording_network(true);
    create_task(&transport, "run-wide", "wf").await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let seen = seen.clone();
        let calls = calls.clone();
        registry.register_with_policy(
            "wf",
            move |ctx, _args| {
                let seen = seen.clone();
                let calls = calls.clone();
                async move {
                    seen.lock()
                        .unwrap()
                        .push((ctx.retry_attempt(), ctx.retry_attempt_scope()));
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(ClientError::Rejected("permanent".to_owned()))
                }
            },
            policy(3),
        );
    }
    let registry = Arc::new(registry);

    for _ in 0..3 {
        run_once(&transport, &registry, "run-wide").await;
    }

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (0, RetryAttemptScope::RunWide),
            (1, RetryAttemptScope::RunWide),
            (2, RetryAttemptScope::RunWide)
        ]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let releases = releases.lock().unwrap().clone();
    assert_eq!(releases.len(), 2, "only retryable failures release");
    let expected = decision(&policy(3), RetryFailureClass::Business);
    for release in releases.iter() {
        assert_eq!(
            release["retry"],
            json!({
                "policyId": expected.policy_id.as_str(),
                "failureClass": "business",
                "retryAfter": 0,
            })
        );
    }
    assert!(PromiseClient::new(transport.clone())
        .get("run-wide")
        .await
        .unwrap()
        .is_rejected());
}

#[tokio::test]
async fn worker_local_fallback_sends_no_retry_decision() {
    let (_network, transport, releases) = recording_network(false);
    create_task(&transport, "worker-local", "wf").await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    {
        let seen = seen.clone();
        registry.register_with_policy(
            "wf",
            move |ctx, _args| {
                let seen = seen.clone();
                async move {
                    seen.lock()
                        .unwrap()
                        .push((ctx.retry_attempt(), ctx.retry_attempt_scope()));
                    Err(ClientError::Rejected("local".to_owned()))
                }
            },
            policy(2),
        );
    }
    let registry = Arc::new(registry);

    run_once(&transport, &registry, "worker-local").await;
    run_once(&transport, &registry, "worker-local").await;

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (0, RetryAttemptScope::WorkerLocal),
            (1, RetryAttemptScope::WorkerLocal)
        ]
    );
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .all(|(_, scope)| scope.as_str() == "worker-local"));
    let releases = releases.lock().unwrap().clone();
    assert_eq!(releases.len(), 1);
    assert!(releases[0].get("retry").is_none());
    let stored = task_json(&transport, "worker-local").await;
    for field in ["attemptCount", "policyId", "failureClass", "nextRetryAt"] {
        assert!(stored.get(field).is_none(), "{field}");
    }
}

#[tokio::test]
async fn replacement_worker_continues_the_retained_budget() {
    let network = Arc::new(LocalNetwork::new().with_retry_accounting(true));
    let transport = transport(network);
    create_task(&transport, "replacement", "wf").await;
    let retry = policy(3);
    let version = task_version(&transport, "replacement").await;
    let (acquired, _) = task_acquire(&transport, "replacement", version, "worker-a", 30_000)
        .await
        .unwrap();
    task_release_with_retry(
        &transport,
        "replacement",
        acquired.version,
        Some(decision(&retry, RetryFailureClass::Business)),
    )
    .await
    .unwrap();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    {
        let seen = seen.clone();
        registry.register_with_policy(
            "wf",
            move |ctx, _args| {
                let seen = seen.clone();
                async move {
                    seen.lock()
                        .unwrap()
                        .push((ctx.retry_attempt(), ctx.retry_attempt_scope()));
                    Ok(Value::default())
                }
            },
            retry,
        );
    }
    run_once(&transport, &Arc::new(registry), "replacement").await;

    assert_eq!(*seen.lock().unwrap(), vec![(1, RetryAttemptScope::RunWide)]);
}

#[tokio::test]
async fn retained_policy_mismatch_rejects_before_the_handler_runs() {
    let network = Arc::new(LocalNetwork::new().with_retry_accounting(true));
    let transport = transport(network);
    create_task(&transport, "mismatch", "wf").await;
    let first_policy = policy(3);
    let version = task_version(&transport, "mismatch").await;
    let (acquired, _) = task_acquire(&transport, "mismatch", version, "worker-a", 30_000)
        .await
        .unwrap();
    task_release_with_retry(
        &transport,
        "mismatch",
        acquired.version,
        Some(decision(&first_policy, RetryFailureClass::Business)),
    )
    .await
    .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let calls = calls.clone();
        registry.register_with_policy(
            "wf",
            move |_ctx, _args| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Value::default())
                }
            },
            RetryPolicy {
                max_attempts: 3,
                base_delay_ms: 1,
                max_delay_ms: 1,
                multiplier: 1.0,
                policy_id: None,
            },
        );
    }
    run_once(&transport, &Arc::new(registry), "mismatch").await;

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let promise = PromiseClient::new(transport.clone())
        .get("mismatch")
        .await
        .unwrap();
    assert!(promise.is_rejected());
    assert_eq!(
        promise
            .value
            .headers
            .as_ref()
            .unwrap()
            .get("workflow:error"),
        Some(&"retry_policy_mismatch".to_owned())
    );
}

#[tokio::test]
async fn exhausted_retained_budget_rejects_before_the_handler_runs() {
    let network = Arc::new(LocalNetwork::new().with_retry_accounting(true));
    let transport = transport(network);
    create_task(&transport, "exhausted", "wf").await;
    let retry = policy(2);
    for worker in ["worker-a", "worker-b"] {
        let version = task_version(&transport, "exhausted").await;
        let (acquired, _) = task_acquire(&transport, "exhausted", version, worker, 30_000)
            .await
            .unwrap();
        task_release_with_retry(
            &transport,
            "exhausted",
            acquired.version,
            Some(decision(&retry, RetryFailureClass::Business)),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        task_json(&transport, "exhausted").await["attemptCount"],
        json!(2)
    );

    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let calls = calls.clone();
        registry.register_with_policy(
            "wf",
            move |_ctx, _args| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Value::default())
                }
            },
            retry,
        );
    }
    run_once(&transport, &Arc::new(registry), "exhausted").await;

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let promise = PromiseClient::new(transport.clone())
        .get("exhausted")
        .await
        .unwrap();
    assert!(promise.is_rejected());
    assert!(promise
        .value
        .data
        .as_deref()
        .is_some_and(|data| data.contains("exhausted after 2 charged failure(s)")));
}

struct MismatchReleaseNetwork {
    inner: Arc<dyn Network>,
    armed: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl Network for MismatchReleaseNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        if self.armed.load(Ordering::SeqCst)
            && request["kind"] == "task.release"
            && !request["data"]["retry"].is_null()
        {
            return Ok(json!({
                "kind": "task.release",
                "head": {
                    "corrId": request["head"]["corrId"],
                    "status": 409,
                    "version": VERSION,
                },
                "data": {
                    "code": "retry_policy_mismatch",
                    "message": "retry policy mismatch",
                    "expectedPolicyId": "policy-b",
                    "providedPolicyId": request["data"]["retry"]["policyId"],
                }
            })
            .to_string());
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

    fn retry_accounting_capability(&self) -> Option<bool> {
        Some(true)
    }
}

#[tokio::test]
async fn release_mismatch_is_a_terminal_typed_rejection() {
    let inner = Arc::new(LocalNetwork::new().with_retry_accounting(true));
    let network = Arc::new(MismatchReleaseNetwork {
        inner: inner.clone(),
        armed: std::sync::atomic::AtomicBool::new(false),
    });
    let transport = transport(network.clone());
    create_task(&transport, "release-mismatch", "wf").await;
    let retry = policy(3);
    let version = task_version(&transport, "release-mismatch").await;
    let (acquired, _) = task_acquire(&transport, "release-mismatch", version, "worker-a", 30_000)
        .await
        .unwrap();
    task_release_with_retry(
        &transport,
        "release-mismatch",
        acquired.version,
        Some(decision(&retry, RetryFailureClass::Business)),
    )
    .await
    .unwrap();
    network.armed.store(true, Ordering::SeqCst);

    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    {
        let calls = calls.clone();
        registry.register_with_policy(
            "wf",
            move |_ctx, _args| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(ClientError::Rejected("boom".to_owned()))
                }
            },
            retry,
        );
    }
    run_once(&transport, &Arc::new(registry), "release-mismatch").await;

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let promise = PromiseClient::new(transport.clone())
        .get("release-mismatch")
        .await
        .unwrap();
    assert!(promise.is_rejected());
    assert_eq!(
        promise
            .value
            .headers
            .as_ref()
            .unwrap()
            .get("workflow:error"),
        Some(&"retry_policy_mismatch".to_owned())
    );
}

#[test]
fn exhaustion_boundary_is_checked_before_an_execution() {
    let policy = policy(3);
    assert!(policy.may_execute(FailedAttempts::new(0)));
    assert!(policy.may_execute(FailedAttempts::new(2)));
    assert!(!policy.may_execute(FailedAttempts::new(3)));
    assert!(self::policy(0).may_execute(FailedAttempts::new(0)));
    assert!(!self::policy(0).may_execute(FailedAttempts::new(1)));
}

#[test]
fn retry_policy_id_type_enforces_engine_bounds() {
    assert!(RetryPolicyId::new("").is_err());
    assert!(RetryPolicyId::new("x".repeat(257)).is_err());
    assert!(RetryPolicyId::new("bad\0id").is_err());
    assert_eq!(RetryPolicyId::new("policy-a").unwrap().as_str(), "policy-a");
}
