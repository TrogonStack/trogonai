mod common;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use common::{LiveServer, Path};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{task_acquire, task_release_with_retry, PromiseClient};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::{RetryFailureClass, Task, TaskRetryDecision};
use durable_nats_sdk::worker::process_task;
use durable_nats_wasm_worker::{Capture, ModuleHash, Outcome, WasmWorker, MODULE_TAG};
use serde_json::{json, Value};

// Both releases wait on the same external approval. Their outputs identify
// which component resumed each run, even though the function name is unchanged.
fn component(release: i64) -> Vec<u8> {
    wat::parse_str(format!(
        r#"
(component
  (import "durable:nats/workflow@1.0.0" (instance $host
    (export "external" (func (param "id" string) (result (result string (error string)))))))
  (core module $heap
    (memory (export "memory") 1)
    (func (export "realloc") (param i32 i32 i32 i32) (result i32) i32.const 128))
  (core instance $mem (instantiate $heap))
  (alias core export $mem "memory" (core memory $memory))
  (alias core export $mem "realloc" (core func $realloc))
  (core func $external (canon lower (func $host "external")
    (memory $memory) (realloc $realloc)))
  (core module $guest
    (import "m" "memory" (memory 1))
    (import "m" "external" (func $wait (param i32 i32 i32)))
    (data (i32.const 0) "gate")
    (func (export "run") (param i64) (result i64)
      (call $wait (i32.const 0) (i32.const 4) (i32.const 32))
      (if (i32.load8_u (i32.const 32)) (then unreachable))
      (i64.const {release})))
  (core instance $app (instantiate $guest (with "m" (instance
    (export "memory" (memory $memory))
    (export "external" (func $external))))))
  (func (export "run") (param "input" s64) (result s64)
    (canon lift (core func $app "run"))))"#
    ))
    .unwrap()
}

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
    let old = component(1);
    let new = component(2);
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
            let capture = Capture::parse(&server.capture(origin, id).await).unwrap();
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
            let capture = Capture::parse(&server.capture(origin, id).await).unwrap();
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
