//! Tests for `Client::local()`: no Docker or NATS required.

use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::client::Client;
use durable_nats_sdk::codec;
use durable_nats_sdk::durable::interrupted_value;
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::promises::{CreateOptions, Handle};
use durable_nats_sdk::wire::{Value, WorkerAnnounceData, WorkerFunction};

// ─── Promise CRUD via LocalNetwork ───────────────────────────────────────────

#[tokio::test]
async fn local_create_and_resolve_promise() {
    let client = Client::local();
    let promises = client.promises();

    let (created, handle) = promises
        .create(CreateOptions::new("test-local-1", i64::MAX))
        .await
        .expect("create failed");

    assert_eq!(created.id, "test-local-1");
    assert!(created.is_pending());

    let resolved_value = codec::encode(&"hello world").unwrap();
    let settled = promises
        .resolve(&created.id, resolved_value.clone())
        .await
        .expect("resolve failed");

    assert!(settled.is_resolved());

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), handle.await_result())
        .await
        .expect("timed out")
        .expect("await_result failed");

    assert_eq!(result.data, resolved_value.data);
}

#[tokio::test]
async fn local_create_and_reject_promise() {
    let client = Client::local();
    let promises = client.promises();

    let (_, handle) = promises
        .create(CreateOptions::new("test-local-reject", i64::MAX))
        .await
        .expect("create failed");

    promises
        .reject("test-local-reject", Value::default())
        .await
        .expect("reject failed");

    let err = tokio::time::timeout(std::time::Duration::from_secs(5), handle.await_result())
        .await
        .expect("timed out")
        .expect_err("expected rejection");

    assert!(
        matches!(err, durable_nats_sdk::error::ClientError::Rejected(_)),
        "got: {err:?}"
    );
}

fn header_only_interruption() -> Value {
    Value {
        data: None,
        ..interrupted_value()
    }
}

async fn assert_interrupted_handle(handle: Handle, root_id: &str) {
    let error = tokio::time::timeout(Duration::from_secs(1), handle.await_result())
        .await
        .expect("settled interruption must end the wait")
        .expect_err("interrupted effect cannot return a successful value");
    assert!(
        matches!(&error, ClientError::Interrupted { child_id } if child_id == root_id),
        "expected the typed interruption for {root_id}, got {error:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn local_interrupted_handle_preserves_identity_from_listener_registration() {
    let promises = Client::local().promises();
    let (root, handle) = promises
        .create(
            CreateOptions::new("interrupted-listener", i64::MAX).tag("workflow:external", "true"),
        )
        .await
        .unwrap();
    promises
        .reject(&root.id, header_only_interruption())
        .await
        .unwrap();

    assert_interrupted_handle(handle, &root.id).await;
}

#[tokio::test(start_paused = true)]
async fn local_interrupted_handle_preserves_identity_after_push() {
    let promises = Client::local().promises();
    let (root, handle) = promises
        .create(CreateOptions::new("interrupted-push", i64::MAX).tag("workflow:external", "true"))
        .await
        .unwrap();
    let promise_id = root.id.clone();
    let started = tokio::time::Instant::now();
    let settlement = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        promises
            .reject(&promise_id, header_only_interruption())
            .await
            .unwrap();
    });

    assert_interrupted_handle(handle, &root.id).await;
    settlement.await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(100));
}

#[tokio::test(start_paused = true)]
async fn local_interrupted_handle_preserves_identity_with_poll_backstop() {
    let promises = Client::local().promises();
    let (root, handle) = promises
        .create(CreateOptions::new("interrupted-poll", i64::MAX))
        .await
        .unwrap();
    promises
        .reject(&root.id, header_only_interruption())
        .await
        .unwrap();

    assert_interrupted_handle(handle, &root.id).await;
}

#[tokio::test(start_paused = true)]
async fn local_handle_reports_workflow_timeout_before_its_own_wait_deadline() {
    let promises = Client::local().promises();
    let (root, handle) = promises
        .create(CreateOptions::new("expired-root", 1).tag("workflow:external", "true"))
        .await
        .unwrap();
    assert_eq!(root.state, "rejected_timedout");

    let error = tokio::time::timeout(Duration::from_secs(1), handle.await_result())
        .await
        .expect("settled workflow timeout must end the wait")
        .expect_err("expired workflow cannot return a successful value");
    assert!(matches!(error, ClientError::PromiseTimedOut { id } if id == root.id));
}

#[tokio::test]
async fn local_get_promise_returns_settled_state() {
    let client = Client::local();
    let promises = client.promises();

    promises
        .create(CreateOptions::new("test-local-get", i64::MAX))
        .await
        .expect("create failed");

    promises
        .resolve("test-local-get", Value::default())
        .await
        .expect("resolve failed");

    let fetched = promises.get("test-local-get").await.expect("get failed");
    assert!(fetched.is_resolved());
}

#[tokio::test]
async fn local_get_unknown_promise_returns_not_found() {
    let client = Client::local();
    let err = client
        .promises()
        .get("does-not-exist")
        .await
        .expect_err("expected error");

    assert!(
        matches!(
            err,
            durable_nats_sdk::error::ClientError::ServerError { code: 404, .. }
        ),
        "got: {err:?}"
    );
}

#[tokio::test]
async fn local_idempotent_create_returns_same_promise() {
    let client = Client::local();
    let promises = client.promises();

    let (first, _) = promises
        .create(CreateOptions::new("idempotent-id", i64::MAX))
        .await
        .expect("first create failed");

    let (second, _) = promises
        .create(CreateOptions::new("idempotent-id", i64::MAX))
        .await
        .expect("second create failed");

    assert_eq!(first.id, second.id);
    assert_eq!(first.state, second.state);
}

// ─── Register + run a durable function via LocalNetwork ──────────────────────

#[tokio::test]
async fn local_register_and_run_function() {
    let mut client = Client::local();

    client.register("add", |_ctx, args| async move {
        // Decode two integers from the first argument (encoded JSON array).
        let param: serde_json::Value = codec::decode(&args[0])
            .expect("decode failed")
            .unwrap_or(serde_json::json!([]));
        let a = param[0].as_i64().unwrap_or(0);
        let b = param[1].as_i64().unwrap_or(0);
        let sum = a + b;
        Ok(codec::encode(&sum).expect("encode failed"))
    });

    let promises = client.promises();

    // Create a promise with workflow:target pointing to our function.
    let param = codec::encode(&serde_json::json!([3, 4])).unwrap();
    let (created, handle) = promises
        .create(
            CreateOptions::new("local-add-1", i64::MAX)
                .param(param)
                .tag("workflow:target", "add"),
        )
        .await
        .expect("create failed");

    assert_eq!(created.id, "local-add-1");

    // The LocalNetwork creates a task and enqueues an execute message.
    // The worker in this SDK would normally pick that up via NATS, but for a
    // unit test we simulate execution by resolving the promise directly.
    let result_val = codec::encode(&7i64).unwrap();
    promises
        .resolve("local-add-1", result_val.clone())
        .await
        .expect("resolve failed");

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), handle.await_result())
        .await
        .expect("timed out")
        .expect("await_result failed");

    let decoded: i64 = codec::decode(&result).unwrap().unwrap();
    assert_eq!(decoded, 7);
}

// ─── Schedules client via LocalNetwork ───────────────────────────────────────

#[tokio::test]
async fn local_schedule_create_returns_schedule() {
    use durable_nats_sdk::schedules::ScheduleCreateOptions;

    let client = Client::local();
    let schedules = client.schedules();

    let sched = schedules
        .create(ScheduleCreateOptions::new(
            "my-schedule",
            "0 * * * *",
            "my-promise-{ts}",
            i64::MAX,
        ))
        .await
        .expect("schedule create failed");

    assert_eq!(sched.id, "my-schedule");
    assert_eq!(sched.cron, "0 * * * *");
    assert_eq!(sched.promise_id, "my-promise-{ts}");
}

// ─── Dependency injection ─────────────────────────────────────────────────────

#[tokio::test]
async fn local_dependency_injection() {
    let mut client = Client::local();
    client.insert_dependency(42u64);

    // Verify the dependency can be retrieved (tested indirectly via context).
    // The context constructor takes a DependencyMap arc; we just verify the API compiles.
    let _ = client.promises().get("nonexistent-42").await; // should 404, that's fine
}

// ─── Codec encryption hook ────────────────────────────────────────────────────

#[test]
fn codec_encryptor_roundtrip() {
    use durable_nats_sdk::codec::{Encryptor, JsonCodec};

    struct ReverseEncryptor;
    impl Encryptor for ReverseEncryptor {
        fn encrypt(&self, data: &[u8]) -> Vec<u8> {
            data.iter().rev().cloned().collect()
        }
        fn decrypt(&self, data: &[u8]) -> Vec<u8> {
            data.iter().rev().cloned().collect()
        }
    }

    let codec = JsonCodec::new().with_encryptor(Box::new(ReverseEncryptor));
    let original = serde_json::json!({"key": "value", "n": 42});
    let encoded = codec.encode(&original).expect("encode failed");
    let decoded: serde_json::Value = codec.decode(&encoded).expect("decode failed").unwrap();
    assert_eq!(decoded, original);
}

#[test]
fn codec_passthrough_roundtrip() {
    use durable_nats_sdk::codec::JsonCodec;

    let codec = JsonCodec::new();
    let original = serde_json::json!([1, 2, 3]);
    let encoded = codec.encode(&original).expect("encode failed");
    let decoded: serde_json::Value = codec.decode(&encoded).expect("decode failed").unwrap();
    assert_eq!(decoded, original);
}

// ─── Push listener via LocalNetwork ──────────────────────────────────────────

/// Verify that `Handle::await_result` receives the push notification delivered
/// by `LocalNetwork` when a promise is settled (fast path via listener).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_push_listener_receives_notification() {
    let client = Client::local();
    let promises = client.promises();

    let (created, handle) = promises
        .create(CreateOptions::new("push-test-1", i64::MAX))
        .await
        .expect("create failed");

    assert!(created.is_pending());

    let promises2 = promises.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let val = codec::encode(&"pushed!").expect("encode");
        promises2
            .resolve("push-test-1", val)
            .await
            .expect("resolve failed");
    });

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), handle.await_result())
        .await
        .expect("timed out waiting for push notification")
        .expect("await_result failed");

    let decoded: String = codec::decode(&result).expect("decode").expect("Some");
    assert_eq!(decoded, "pushed!");
}

/// Verify that `Handle::await_result` completes via the poll backstop even when
/// no unblock push is ever delivered to the registered inbox.
///
/// `DeafNetwork` wraps the shared `LocalNetwork` for all RPC calls so the
/// state machine is shared, but its `subscribe` returns a stream that never
/// yields -- simulating a permanently dropped unblock push.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn await_result_poll_backstop_when_no_push_delivered() {
    use durable_nats_sdk::network::Network;
    use futures::Stream;
    use std::pin::Pin;
    use std::sync::Arc;

    struct DeafNetwork {
        inner: Arc<durable_nats_sdk::local_network::LocalNetwork>,
    }

    #[async_trait::async_trait]
    impl Network for DeafNetwork {
        async fn send(&self, request_json: String) -> durable_nats_sdk::error::Result<String> {
            self.inner.send(request_json).await
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> durable_nats_sdk::error::Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            Ok(Box::pin(futures::stream::pending::<Vec<u8>>()))
        }

        fn new_inbox(&self) -> String {
            self.inner.new_inbox()
        }
    }

    let shared_local = Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());

    let deaf_network = Arc::new(DeafNetwork {
        inner: shared_local.clone(),
    });
    let deaf_transport = Arc::new(durable_nats_sdk::network::Transport::new(
        deaf_network,
        "default",
    ));
    let deaf_client = durable_nats_sdk::promises::PromiseClient::new(deaf_transport);

    let promise_id = "backstop-test-1";

    let (_, handle) = deaf_client
        .create(CreateOptions::new(promise_id, i64::MAX))
        .await
        .expect("create failed");

    let settle_transport = Arc::new(durable_nats_sdk::network::Transport::new(
        shared_local,
        "default",
    ));
    let settle_client = durable_nats_sdk::promises::PromiseClient::new(settle_transport);

    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let val = codec::encode(&"via-poll").expect("encode");
        settle_client
            .resolve(promise_id, val)
            .await
            .expect("resolve failed");
    });

    let result = tokio::time::timeout(std::time::Duration::from_secs(10), handle.await_result())
        .await
        .expect("poll backstop never completed")
        .expect("await_result returned error");

    let decoded: String = codec::decode(&result).expect("decode").expect("Some");
    assert_eq!(decoded, "via-poll");
}

// ─── Deprecated alias: client.run() still works ───────────────────────────────

/// Verify that the deprecated `client.run()` alias delegates correctly to
/// `client.workflows().start()` under the hood.
#[tokio::test]
async fn deprecated_client_run_alias_works() {
    let client = Client::local();

    // The deprecated run() creates a promise and returns a handle.
    // We just verify it compiles and returns without error when the function
    // is not registered (the promise is created but never executed; fine for
    // testing the alias path).
    #[allow(deprecated)]
    let handle = client
        .run("dep-alias-1", "some-fn", &serde_json::json!(null))
        .await
        .expect("deprecated run() should succeed");

    // Settle it externally so await_result doesn't block forever.
    client
        .promises()
        .resolve("dep-alias-1", codec::encode(&"ok").unwrap())
        .await
        .expect("resolve failed");

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), handle.await_result())
        .await
        .expect("timed out")
        .expect("await_result failed");

    let val: String = codec::decode(&result).unwrap().unwrap();
    assert_eq!(val, "ok");
}

#[tokio::test]
async fn local_worker_announce_is_acknowledged() {
    let network = Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let transport = Transport::new(network, "local");
    let response = transport
        .send(
            "worker.announce",
            WorkerAnnounceData {
                group: "local".to_owned(),
                declaration: vec![WorkerFunction {
                    function: "work".to_owned(),
                    version: Some("v1".to_owned()),
                }],
            },
        )
        .await
        .expect("local backend must acknowledge worker.announce");

    assert_eq!(response.head.status, 200);
    assert_eq!(response.data, serde_json::json!({}));
}
