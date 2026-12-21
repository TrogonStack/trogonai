//! Live signal inbox coverage against the real engine.
//!
//! Requires Docker and a `durable-nats` binary built from the same revision.
//! Run with:
//!   cargo test --test signal_live_test -- --include-ignored --test-threads=1

use std::path::PathBuf;
use std::sync::Arc;

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::NatsNetwork;
use durable_nats_sdk::signals::{
    SignalBindOptions, SignalClient, SignalReceiveOptions, SignalSendOptions,
};
use durable_nats_sdk::wire::Value;
use serde_json::{json, Value as Json};

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

fn value_of(payload: &Json) -> Value {
    serde_json::from_value(payload.clone()).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn signal_inbox_round_trip_over_connect() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let config = ClientConfig::new(live.nats_url(), live.http_url())
        .group("signal-live")
        .pid("signal-live-pid");
    let client = Client::connect(config).await.expect("connect");
    let signals = client.signals();

    let sent = signals
        .send(
            SignalSendOptions::new("order-42", "approval", "m-1")
                .payload(Value {
                    headers: None,
                    data: Some("aGVsbG8=".to_owned()),
                })
                .inbox_capacity(8)
                .signal_capacity(8),
        )
        .await
        .expect("send");
    assert_eq!(sent.receipt.sequence, 1, "{sent:?}");
    assert_eq!(sent.receipt.state, "accepted", "{sent:?}");
    assert!(!sent.duplicate, "{sent:?}");

    let duplicate = signals
        .send(
            SignalSendOptions::new("order-42", "approval", "m-1")
                .payload(Value {
                    headers: None,
                    data: Some("aGVsbG8=".to_owned()),
                })
                .inbox_capacity(8)
                .signal_capacity(8),
        )
        .await
        .expect("duplicate send");
    assert!(duplicate.duplicate, "{duplicate:?}");
    assert_eq!(duplicate.receipt.sequence, 1, "{duplicate:?}");

    let conflict = signals
        .send(
            SignalSendOptions::new("order-42", "approval", "m-1").payload(Value {
                headers: None,
                data: Some("ZGlmZmVyZW50".to_owned()),
            }),
        )
        .await
        .expect_err("same identity with a different payload");
    match &conflict {
        ClientError::ServerReply { code, data, .. } => {
            assert_eq!(*code, 409, "{conflict:?}");
            assert_eq!(data["code"], "conflict", "{conflict:?}");
            assert_eq!(data["receipt"]["sequence"], 1, "{conflict:?}");
            assert_eq!(data["receipt"]["messageId"], "m-1", "{conflict:?}");
        }
        other => panic!("expected structured conflict, got {other:?}"),
    }
    // The typed Connect detail carries the original receipt; the receipt
    // operation remains the explicit read path.
    let conflict_receipt = signals
        .receipt("order-42", "approval", "m-1")
        .await
        .expect("receipt after conflict");
    assert_eq!(conflict_receipt.receipt.sequence, 1, "{conflict_receipt:?}");

    let receipt = signals
        .receipt("order-42", "approval", "m-1")
        .await
        .expect("receipt");
    assert_eq!(receipt.receipt.sequence, 1, "{receipt:?}");
    assert_eq!(receipt.receipt.state, "accepted", "{receipt:?}");

    let bound = signals
        .bind(SignalBindOptions::new("order-42", 1, "task-a"))
        .await
        .expect("bind");
    assert_eq!(bound.active_generation, 1, "{bound:?}");
    assert_eq!(bound.task_id, "task-a", "{bound:?}");

    let received = signals
        .receive(
            SignalReceiveOptions::new("order-42", "approval")
                .generation(1)
                .cursor(0),
        )
        .await
        .expect("receive");
    assert!(!received.replay, "{received:?}");
    let message = received.message.as_ref().expect("delivered message");
    assert_eq!(message.receipt.sequence, 1, "{received:?}");
    assert_eq!(message.receipt.delivery_count, 1, "{received:?}");
    assert_eq!(
        message.payload.data.as_deref(),
        Some("aGVsbG8="),
        "{received:?}"
    );

    let replay = signals
        .receive(
            SignalReceiveOptions::new("order-42", "approval")
                .generation(1)
                .cursor(0),
        )
        .await
        .expect("replay receive");
    assert!(replay.replay, "{replay:?}");
    assert_eq!(
        replay.message.as_ref().unwrap().receipt.delivery_count,
        1,
        "{replay:?}"
    );

    let closed = signals.close("order-42").await.expect("close");
    assert_eq!(closed.state, "terminal", "{closed:?}");
    let closed_again = signals.close("order-42").await.expect("repeat close");
    assert_eq!(closed_again.state, "terminal", "{closed_again:?}");

    let terminal_bind = signals
        .bind(SignalBindOptions::new("order-42", 2, "task-b"))
        .await
        .expect_err("terminal inbox refuses a new bind");
    match &terminal_bind {
        ClientError::ServerReply { code, data, .. } => {
            assert_eq!(*code, 409, "{terminal_bind:?}");
            assert_eq!(data["code"], "workflow_finished", "{terminal_bind:?}");
            assert_eq!(data["activeGeneration"], 1, "{terminal_bind:?}");
        }
        other => panic!("expected structured terminal refusal, got {other:?}"),
    }

    let full_first = signals
        .send(
            SignalSendOptions::new("full-inbox", "approval", "m-1")
                .inbox_capacity(1)
                .signal_capacity(1),
        )
        .await
        .expect("first message fills the inbox");
    assert_eq!(full_first.receipt.sequence, 1, "{full_first:?}");
    let full = signals
        .send(SignalSendOptions::new("full-inbox", "approval", "m-2"))
        .await
        .expect_err("second message exceeds capacity");
    match &full {
        ClientError::ServerReply { code, data, .. } => {
            assert_eq!(*code, 429, "{full:?}");
            assert_eq!(data["code"], "inbox_full", "{full:?}");
            assert_eq!(data["retryable"], true, "{full:?}");
            assert!(data.get("activeGeneration").is_some(), "{full:?}");
        }
        other => panic!("expected structured capacity refusal, got {other:?}"),
    }

    let expired = signals
        .send(SignalSendOptions::new("expired-inbox", "approval", "m-1").timeout_at(1))
        .await
        .expect_err("past deadline");
    match &expired {
        ClientError::ServerReply { code, data, .. } => {
            assert_eq!(*code, 410, "{expired:?}");
            assert_eq!(data["code"], "expired", "{expired:?}");
        }
        other => panic!("expected structured expiry refusal, got {other:?}"),
    }

    live.close().await.expect("live harness cleanup");
}

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../conformance/wire_vectors.json")
}

fn send_options(data: &Json) -> SignalSendOptions {
    let mut options = SignalSendOptions::new(
        data["inbox"].as_str().unwrap(),
        data["signal"].as_str().unwrap(),
        data["messageId"].as_str().unwrap(),
    );
    if let Some(payload) = data.get("payload") {
        options = options.payload(value_of(payload));
    }
    if let Some(timeout_at) = data.get("timeoutAt").and_then(Json::as_i64) {
        options = options.timeout_at(timeout_at);
    }
    if let Some(generation) = data.get("generation").and_then(Json::as_u64) {
        options = options.generation(generation);
    }
    if let Some(capacity) = data.get("inboxCapacity").and_then(Json::as_u64) {
        options = options.inbox_capacity(capacity);
    }
    if let Some(capacity) = data.get("signalCapacity").and_then(Json::as_u64) {
        options = options.signal_capacity(capacity);
    }
    options
}

fn receive_options(data: &Json) -> SignalReceiveOptions {
    let mut options = SignalReceiveOptions::new(
        data["inbox"].as_str().unwrap(),
        data["signal"].as_str().unwrap(),
    );
    if let Some(task_id) = data.get("taskId").and_then(Json::as_str) {
        options = options.task_id(task_id);
    }
    if let Some(version) = data.get("version").and_then(Json::as_i64) {
        options = options.version(version as i32);
    }
    if let Some(generation) = data.get("generation").and_then(Json::as_u64) {
        options = options.generation(generation);
    }
    if let Some(cursor) = data.get("cursor").and_then(Json::as_u64) {
        options = options.cursor(cursor);
    }
    if let Some(wait) = data.get("wait").and_then(Json::as_bool) {
        options = options.wait(wait);
    }
    options
}

/// Vectors whose request the SDK refuses before sending, so the engine's
/// status for them is only reachable by a raw client.
const REFUSED_BEFORE_SENDING: &[&str] = &["bind-rejects-generation-zero"];

enum Observed {
    Ok(Json),
    Err { status: i32, data: Json },
    Refused(String),
}

impl Observed {
    fn status(&self) -> i32 {
        match self {
            Observed::Ok(_) => 200,
            Observed::Err { status, .. } => *status,
            Observed::Refused(message) => panic!("refused before sending: {message}"),
        }
    }

    fn data(&self) -> &Json {
        match self {
            Observed::Ok(data) => data,
            Observed::Err { data, .. } => data,
            Observed::Refused(message) => panic!("refused before sending: {message}"),
        }
    }

    fn field(&self, field: &str) -> Option<&Json> {
        self.data()
            .get(field)
            .or_else(|| self.data().get("receipt")?.get(field))
            .or_else(|| self.data().get("message")?.get(field))
    }
}

fn observe_result(result: Result<Json>) -> Observed {
    match result {
        Ok(data) => Observed::Ok(data),
        Err(ClientError::ServerError { code, message }) => Observed::Err {
            status: code,
            data: json!(message),
        },
        Err(ClientError::ServerReply { code, data, .. }) => Observed::Err { status: code, data },
        Err(ClientError::InvalidRequest { message, .. }) => Observed::Refused(message),
        Err(other) => panic!("unexpected signal error: {other:?}"),
    }
}

async fn call(signals: &SignalClient, kind: &str, data: &Json) -> Observed {
    match kind {
        "signal.send" => {
            let result = signals.send(send_options(data)).await.map(|outcome| {
                json!({
                    "receipt": outcome.receipt,
                    "duplicate": outcome.duplicate,
                    "activeGeneration": outcome.active_generation,
                })
            });
            observe_result(result)
        }
        "signal.receive" => {
            let result = signals.receive(receive_options(data)).await.map(|outcome| {
                json!({
                    "message": outcome.message,
                    "waiting": outcome.waiting,
                    "replay": outcome.replay,
                    "activeGeneration": outcome.active_generation,
                    "compacted": outcome.compacted,
                    "receipt": outcome.receipt,
                })
            });
            observe_result(result)
        }
        "signal.bind" => {
            let result = signals
                .bind(SignalBindOptions::new(
                    data["inbox"].as_str().unwrap(),
                    data["generation"].as_u64().unwrap(),
                    data["taskId"].as_str().unwrap(),
                ))
                .await
                .map(|outcome| {
                    json!({
                        "inbox": outcome.inbox,
                        "activeGeneration": outcome.active_generation,
                        "taskId": outcome.task_id,
                    })
                });
            observe_result(result)
        }
        "signal.receipt" => {
            let result = signals
                .receipt(
                    data["inbox"].as_str().unwrap(),
                    data["signal"].as_str().unwrap(),
                    data["messageId"].as_str().unwrap(),
                )
                .await
                .map(|outcome| {
                    json!({
                        "receipt": outcome.receipt,
                        "activeGeneration": outcome.active_generation,
                    })
                });
            observe_result(result)
        }
        "signal.close" => {
            let result = signals
                .close(data["inbox"].as_str().unwrap())
                .await
                .map(|outcome| json!({"inbox": outcome.inbox, "state": outcome.state}));
            observe_result(result)
        }
        other => panic!("unknown signal vector kind {other}"),
    }
}

fn check_expectation(observed: &Observed, expected: &Json) {
    for (field, wanted) in expected.as_object().unwrap() {
        match field.as_str() {
            "status" => assert_eq!(observed.status(), wanted.as_i64().unwrap() as i32),
            "message" => match wanted.as_str().unwrap() {
                "null" => assert!(observed.data()["message"].is_null(), "{observed:?}"),
                "present" => assert!(observed.data()["message"].is_object(), "{observed:?}"),
                other => panic!("unknown message expectation {other}"),
            },
            "payload" => assert_eq!(
                observed.data()["message"]["payload"]["data"],
                *wanted,
                "payload"
            ),
            // The engine's own signal_wire_vectors_test checks these
            // internal state expectations. The SDK harness checks the
            // API-visible projection.
            "inboxExists" | "messages" => {}
            "inboxState" => {
                if let Some(state) = observed.data().get("state") {
                    assert_eq!(state, wanted, "inboxState");
                }
            }
            _ => {
                let actual = observed
                    .field(field)
                    .unwrap_or_else(|| panic!("missing field {field} in {observed:?}"));
                assert_eq!(actual, wanted, "{field}");
            }
        }
    }
}

impl std::fmt::Debug for Observed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Observed::Ok(data) => write!(f, "Ok({data})"),
            Observed::Err { status, data } => write!(f, "Err({status}, {data})"),
            Observed::Refused(message) => write!(f, "Refused({message})"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and pre-built durable-nats binary"]
async fn signal_wire_vectors_match_the_sdk_over_nats() {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return;
    };
    let fixture: Json =
        serde_json::from_slice(&std::fs::read(vectors_path()).expect("wire vectors")).unwrap();
    let cases = fixture["signalVectors"].as_array().expect("signalVectors");
    assert!(!cases.is_empty());

    for case in cases {
        let id = case["id"].as_str().unwrap();
        let origin = format!("signal-vec-{id}");
        let network = NatsNetwork::connect(live.nats_url(), origin.clone())
            .await
            .expect("NATS connect");
        let config = ClientConfig::new(live.nats_url(), live.http_url()).group(origin);
        let client = Client::with_network(config, Arc::new(network));
        let signals = client.signals();

        for step in case["steps"].as_array().unwrap() {
            let observed = call(&signals, step["kind"].as_str().unwrap(), &step["data"]).await;
            if REFUSED_BEFORE_SENDING.contains(&id) {
                match observed {
                    Observed::Refused(message) => {
                        assert!(message.contains("positive integer"), "{id}: {message}")
                    }
                    _ => panic!("{id}: expected the SDK to refuse before sending"),
                }
                continue;
            }
            check_expectation(&observed, &step["expect"]);
        }
    }

    live.close().await.expect("live harness cleanup");
}
