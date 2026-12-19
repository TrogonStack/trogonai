mod common;
#[path = "common/compare.rs"]
mod compare;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use common::{guests::rollback_component, LiveServer, Path};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{task_acquire, task_release_with_retry, PromiseClient};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::{RetryFailureClass, Task, TaskRetryDecision};
use durable_nats_sdk::worker::process_task;
use durable_nats_wasm_worker::{Capture, ModuleHash, Outcome, WasmWorker, MODULE_TAG};
use serde_json::{json, Value};

async fn task(transport: &Transport, id: &str) -> Task {
    let response = transport.send("task.get", json!({"id": id})).await.unwrap();
    serde_json::from_value(response.data["task"].clone()).unwrap()
}

async fn deliver(transport: &Arc<Transport>, task: &Task, component: &[u8]) {
    assert_eq!(task.state, "pending");
    let worker = WasmWorker::new(component, transport.clone()).unwrap();
    process_task(
        Arc::new(worker.registry("wf")),
        transport.clone(),
        &task.id,
        task.version,
        "worker",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .unwrap();
}

async fn journal(server: &LiveServer, origin: &str, id: &str) -> Value {
    let mut capture: Value = serde_json::from_slice(&server.capture(origin, id).await).unwrap();
    // Acquiring and releasing the task advances the origin's storage revision.
    capture.as_object_mut().unwrap().remove("revision");
    capture
}

async fn check_mismatch(
    server: &LiveServer,
    origin: &str,
    transport: &Arc<Transport>,
    before: &Task,
    mismatch: &[u8],
) -> Task {
    let id = &before.id;
    let recorded = journal(server, origin, id).await;
    deliver(transport, before, mismatch).await;
    let released = task(transport, id).await;
    assert_eq!(released.state, "pending", "{origin}/{id}: {released:?}");
    assert_eq!(released.version, before.version + 1);
    assert!(released.pid.is_none() && released.ttl.is_none());
    assert_eq!(released.attempt_count, before.attempt_count);
    assert_eq!(released.policy_id, before.policy_id);
    assert_eq!(released.failure_class, before.failure_class);
    assert_eq!(released.next_retry_at, before.next_retry_at);
    assert_eq!(journal(server, origin, id).await, recorded);
    released
}

#[tokio::test]
#[ignore = "requires Docker and the engine"]
async fn rollout_and_rollback_release_mismatched_tasks_for_the_pinned_component() {
    let server = LiveServer::start().await;
    let old = rollback_component(1);
    let new = rollback_component(2);
    let runs = [("old", &old, &new, 1), ("new", &new, &old, 2)];
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for path in Path::ALL {
        let origin = match path {
            Path::Nats => "rollback-nats",
            Path::Connect => "rollback-connect",
        };
        let origin = format!("{origin}-{}-{nonce}", std::process::id());
        let origin = origin.as_str();
        let transport = server.transport(path, origin).await;
        let promises = PromiseClient::new(transport.clone());
        for (id, pinned, _, _) in runs {
            WasmWorker::new(pinned, transport.clone())
                .unwrap()
                .start(id, "wf", 0)
                .await
                .unwrap();
            deliver(&transport, &task(&transport, id).await, pinned).await;
            assert_eq!(task(&transport, id).await.state, "suspended");
            let bytes = server.capture(origin, id).await;
            compare::compare(&bytes, pinned).await;
            let capture = Capture::parse(&bytes).unwrap();
            assert_eq!(
                capture.replay(pinned, None).await.original.outcome,
                Outcome::Frontier {
                    position: "gate".into()
                }
            );
        }

        promises
            .resolve("gate", codec::encode(&42i64).unwrap())
            .await
            .unwrap();
        for (id, pinned, mismatch, expected) in runs {
            let fresh = task(&transport, id).await;
            assert_eq!(fresh.attempt_count.unwrap_or_default(), 0);
            assert!(fresh.failure_class.is_none() && fresh.next_retry_at.is_none());
            let released = check_mismatch(&server, origin, &transport, &fresh, mismatch).await;

            // A release must also preserve an earlier application failure.
            let (lease, _) = task_acquire(&transport, id, released.version, "worker", 30_000)
                .await
                .unwrap();
            let retry = TaskRetryDecision::new(
                RetryPolicy::default_policy().resolve_policy_id().unwrap(),
                RetryFailureClass::Business,
                0,
            )
            .unwrap();
            task_release_with_retry(&transport, id, lease.version, Some(retry))
                .await
                .unwrap();
            let charged = task(&transport, id).await;
            assert_eq!(charged.attempt_count, Some(1));
            assert_eq!(charged.failure_class, Some(RetryFailureClass::Business));
            assert!(charged.next_retry_at.is_some());
            let released = check_mismatch(&server, origin, &transport, &charged, mismatch).await;

            deliver(&transport, &released, pinned).await;
            let root = promises.get(id).await.unwrap();
            assert!(root.is_resolved(), "{root:?}");
            assert_eq!(root.tags[MODULE_TAG], ModuleHash::of(pinned).as_str());
            assert_eq!(codec::decode::<i64>(&root.value).unwrap(), Some(expected));
            let bytes = server.capture(origin, id).await;
            compare::compare(&bytes, pinned).await;
            let capture = Capture::parse(&bytes).unwrap();
            assert_eq!(
                capture.replay(pinned, None).await.original.outcome,
                Outcome::Match
            );
            assert_eq!(
                capture.replay(mismatch, None).await.original.outcome,
                Outcome::DigestMismatch
            );
        }
    }
}
