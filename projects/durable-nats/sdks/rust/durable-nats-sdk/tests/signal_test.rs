//! Typed signal inbox API against scripted transports.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, EffectsCache};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::signals::{
    SignalBindOptions, SignalClient, SignalReceiveOptions, SignalSendOptions,
};
use durable_nats_sdk::wire::{Value, VERSION};
use durable_nats_sdk::worker::Registry;
use futures::Stream;
use serde_json::{json, Value as Json};

struct ScriptedNetwork {
    requests: Mutex<Vec<Json>>,
    replies: Mutex<VecDeque<Json>>,
}

impl ScriptedNetwork {
    fn new(replies: Vec<Json>) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            replies: Mutex::new(replies.into()),
        }
    }

    fn requests(&self) -> Vec<Json> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Network for ScriptedNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        self.requests.lock().unwrap().push(request.clone());
        let mut reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted reply");
        reply["head"]["corrId"] = request["head"]["corrId"].clone();
        Ok(reply.to_string())
    }

    async fn subscribe(
        &self,
        _subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        unreachable!("signal tests do not subscribe")
    }

    fn new_inbox(&self) -> String {
        "_INBOX.signal-test".to_owned()
    }
}

fn client(replies: Vec<Json>) -> (SignalClient, Arc<ScriptedNetwork>) {
    let network = Arc::new(ScriptedNetwork::new(replies));
    let transport = Arc::new(Transport::new(network.clone(), "test-origin"));
    (SignalClient::new(transport), network)
}

fn reply(kind: &str, status: i32, data: Json) -> Json {
    json!({
        "kind": kind,
        "head": {"corrId": "@echo", "status": status, "version": VERSION},
        "data": data,
    })
}

fn receipt() -> Json {
    json!({
        "inbox": "inbox",
        "signal": "approval",
        "messageId": "m-1",
        "sequence": 1,
        "state": "accepted",
        "payloadHash": "hash",
        "acceptedAt": 123,
        "deliveryCount": 0,
        "generation": 0,
    })
}

fn delivery() -> Json {
    json!({
        "inbox": "inbox",
        "signal": "approval",
        "messageId": "m-1",
        "sequence": 1,
        "state": "delivered",
        "payloadHash": "hash",
        "acceptedAt": 123,
        "deliveredAt": 124,
        "deliveryCount": 1,
        "generation": 1,
        "payload": {"data": "aGVsbG8="},
    })
}

fn assert_server_reply(error: &ClientError, status: i32, data_code: &str) {
    match error {
        ClientError::ServerReply { code, data, .. } => {
            assert_eq!(*code, status);
            assert_eq!(data["code"], json!(data_code));
            assert_eq!(error.data_code(), Some(data_code));
            assert!(
                !error.is_ambiguous_reply(),
                "a signal refusal is a known engine status: {error:?}"
            );
        }
        other => panic!("expected structured server reply, got {other:?}"),
    }
}

fn assert_invalid_generation(error: &ClientError, operation: &str) {
    match error {
        ClientError::InvalidRequest {
            operation: actual,
            message,
        } => {
            assert_eq!(actual, operation);
            assert!(message.contains("positive integer"), "{message}");
        }
        other => panic!("expected invalid request, got {other:?}"),
    }
}

#[tokio::test]
async fn send_serializes_all_options_and_parses_the_receipt() {
    let (signals, network) = client(vec![reply(
        "signal.send",
        200,
        json!({"receipt": receipt(), "duplicate": false, "activeGeneration": 0}),
    )]);
    let payload = Value {
        headers: Some([("trace".to_owned(), "abc".to_owned())].into()),
        data: Some("aGVsbG8=".to_owned()),
    };
    let outcome = signals
        .send(
            SignalSendOptions::new("inbox", "approval", "m-1")
                .payload(payload.clone())
                .timeout_at(1_700_000_000_000)
                .generation(2)
                .inbox_capacity(16)
                .signal_capacity(8),
        )
        .await
        .expect("send");

    assert_eq!(outcome.receipt.sequence, 1);
    assert_eq!(outcome.receipt.state, "accepted");
    assert!(!outcome.duplicate);
    assert_eq!(outcome.active_generation, 0);

    let requests = network.requests();
    assert_eq!(requests[0]["kind"], "signal.send");
    assert_eq!(
        requests[0]["data"],
        json!({
            "inbox": "inbox",
            "signal": "approval",
            "messageId": "m-1",
            "payload": {"headers": {"trace": "abc"}, "data": "aGVsbG8="},
            "timeoutAt": 1_700_000_000_000i64,
            "generation": 2,
            "inboxCapacity": 16,
            "signalCapacity": 8,
        })
    );
}

#[tokio::test]
async fn send_duplicate_returns_the_original_receipt() {
    let (signals, _) = client(vec![reply(
        "signal.send",
        200,
        json!({"receipt": receipt(), "duplicate": true, "activeGeneration": 0}),
    )]);
    let outcome = signals
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect("duplicate send");
    assert!(outcome.duplicate);
    assert_eq!(outcome.receipt.sequence, 1);
}

#[tokio::test]
async fn send_conflict_carries_the_original_receipt() {
    let (signals, _) = client(vec![reply(
        "signal.send",
        409,
        json!({"code": "conflict", "message": "different payload", "receipt": receipt()}),
    )]);
    let error = signals
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect_err("conflict");
    assert_server_reply(&error, 409, "conflict");
    assert_eq!(
        error.server_reply_data().unwrap()["receipt"]["sequence"],
        json!(1)
    );
}

#[tokio::test]
async fn send_expired_is_a_structured_refusal() {
    let (signals, _) = client(vec![reply(
        "signal.send",
        410,
        json!({"code": "expired", "message": "deadline passed"}),
    )]);
    let error = signals
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect_err("expired");
    assert_server_reply(&error, 410, "expired");
}

#[tokio::test]
async fn send_generation_closed_exposes_the_active_generation() {
    let (signals, _) = client(vec![reply(
        "signal.send",
        409,
        json!({"code": "generation_closed", "message": "closed", "activeGeneration": 3}),
    )]);
    let error = signals
        .send(SignalSendOptions::new("inbox", "approval", "m-1").generation(2))
        .await
        .expect_err("generation closed");
    assert_server_reply(&error, 409, "generation_closed");
    assert_eq!(
        error.server_reply_data().unwrap()["activeGeneration"],
        json!(3)
    );
}

#[tokio::test]
async fn send_workflow_finished_is_a_structured_refusal() {
    let (signals, _) = client(vec![reply(
        "signal.send",
        409,
        json!({"code": "workflow_finished", "message": "terminal"}),
    )]);
    let error = signals
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect_err("terminal");
    assert_server_reply(&error, 409, "workflow_finished");
}

#[tokio::test]
async fn send_inbox_full_is_retryable() {
    let (signals, _) = client(vec![reply(
        "signal.send",
        429,
        json!({"code": "inbox_full", "message": "full", "retryable": true}),
    )]);
    let error = signals
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect_err("full");
    assert_server_reply(&error, 429, "inbox_full");
    assert_eq!(error.server_reply_data().unwrap()["retryable"], json!(true));
}

#[tokio::test]
async fn receive_empty_returns_no_message() {
    let (signals, network) = client(vec![reply(
        "signal.receive",
        200,
        json!({"message": null, "waiting": false, "replay": false, "activeGeneration": 1}),
    )]);
    let outcome = signals
        .receive(SignalReceiveOptions::new("inbox", "approval").generation(1))
        .await
        .expect("receive");
    assert!(outcome.message.is_none());
    assert!(!outcome.waiting);
    assert_eq!(outcome.active_generation, 1);

    let requests = network.requests();
    assert_eq!(requests[0]["kind"], "signal.receive");
    assert_eq!(
        requests[0]["data"],
        json!({"inbox": "inbox", "signal": "approval", "generation": 1, "wait": false})
    );
}

#[tokio::test]
async fn receive_delivers_and_replay_is_stable() {
    let (signals, _) = client(vec![
        reply(
            "signal.receive",
            200,
            json!({
                "message": delivery(),
                "waiting": false,
                "replay": false,
                "activeGeneration": 1,
            }),
        ),
        reply(
            "signal.receive",
            200,
            json!({
                "message": delivery(),
                "waiting": false,
                "replay": true,
                "activeGeneration": 1,
            }),
        ),
    ]);
    let options = SignalReceiveOptions::new("inbox", "approval")
        .generation(1)
        .cursor(0);
    let first = signals
        .receive(options.clone())
        .await
        .expect("first receive");
    assert!(!first.replay);
    let message = first.message.expect("message");
    assert_eq!(message.receipt.sequence, 1);
    assert_eq!(message.receipt.delivery_count, 1);
    assert_eq!(message.payload.data.as_deref(), Some("aGVsbG8="));

    let second = signals.receive(options).await.expect("replay");
    assert!(second.replay);
    assert_eq!(second.message.unwrap().receipt.delivery_count, 1);
}

#[tokio::test]
async fn receive_wait_reports_suspension() {
    let (signals, _) = client(vec![reply(
        "signal.receive",
        200,
        json!({"message": null, "waiting": true, "replay": false, "activeGeneration": 1}),
    )]);
    let outcome = signals
        .receive(
            SignalReceiveOptions::new("inbox", "approval")
                .task_id("task-a")
                .version(3)
                .wait(true),
        )
        .await
        .expect("waiting receive");
    assert!(outcome.waiting);
    assert!(outcome.message.is_none());
}

#[tokio::test]
async fn receive_compacted_returns_the_retained_receipt() {
    let (signals, _) = client(vec![reply(
        "signal.receive",
        200,
        json!({
            "message": null,
            "receipt": receipt(),
            "compacted": true,
            "replay": true,
            "activeGeneration": 1,
        }),
    )]);
    let outcome = signals
        .receive(
            SignalReceiveOptions::new("inbox", "approval")
                .generation(1)
                .cursor(0),
        )
        .await
        .expect("compacted receive");
    assert!(outcome.compacted);
    assert_eq!(outcome.receipt.unwrap().sequence, 1);
}

#[tokio::test]
async fn receive_generation_closed_is_a_structured_refusal() {
    let (signals, _) = client(vec![reply(
        "signal.receive",
        409,
        json!({"code": "generation_closed", "message": "closed", "activeGeneration": 4}),
    )]);
    let error = signals
        .receive(SignalReceiveOptions::new("inbox", "approval").generation(2))
        .await
        .expect_err("generation closed");
    assert_server_reply(&error, 409, "generation_closed");
}

#[tokio::test]
async fn receive_workflow_finished_is_a_structured_refusal() {
    let (signals, _) = client(vec![reply(
        "signal.receive",
        409,
        json!({"code": "workflow_finished", "message": "terminal"}),
    )]);
    let error = signals
        .receive(SignalReceiveOptions::new("inbox", "approval"))
        .await
        .expect_err("terminal");
    assert_server_reply(&error, 409, "workflow_finished");
}

#[tokio::test]
async fn bind_serializes_options_and_parses_the_outcome() {
    let (signals, network) = client(vec![reply(
        "signal.bind",
        200,
        json!({"inbox": "inbox", "activeGeneration": 2, "taskId": "task-b"}),
    )]);
    let outcome = signals
        .bind(SignalBindOptions::new("inbox", 2, "task-b"))
        .await
        .expect("bind");
    assert_eq!(outcome.inbox, "inbox");
    assert_eq!(outcome.active_generation, 2);
    assert_eq!(outcome.task_id, "task-b");

    let requests = network.requests();
    assert_eq!(requests[0]["kind"], "signal.bind");
    assert_eq!(
        requests[0]["data"],
        json!({"inbox": "inbox", "generation": 2, "taskId": "task-b"})
    );
}

#[tokio::test]
async fn bind_conflict_is_a_structured_refusal() {
    let (signals, _) = client(vec![reply(
        "signal.bind",
        409,
        json!({"code": "conflict", "message": "other task", "activeGeneration": 2, "taskId": "task-a"}),
    )]);
    let error = signals
        .bind(SignalBindOptions::new("inbox", 2, "task-b"))
        .await
        .expect_err("conflict");
    assert_server_reply(&error, 409, "conflict");
}

#[tokio::test]
async fn bind_generation_closed_is_a_structured_refusal() {
    let (signals, _) = client(vec![reply(
        "signal.bind",
        409,
        json!({"code": "generation_closed", "message": "closed", "activeGeneration": 3}),
    )]);
    let error = signals
        .bind(SignalBindOptions::new("inbox", 2, "task-a"))
        .await
        .expect_err("generation closed");
    assert_server_reply(&error, 409, "generation_closed");
}

#[tokio::test]
async fn bind_workflow_finished_is_a_structured_refusal() {
    let (signals, _) = client(vec![reply(
        "signal.bind",
        409,
        json!({"code": "workflow_finished", "message": "terminal"}),
    )]);
    let error = signals
        .bind(SignalBindOptions::new("inbox", 2, "task-a"))
        .await
        .expect_err("terminal");
    assert_server_reply(&error, 409, "workflow_finished");
}

#[tokio::test]
async fn bind_generation_zero_is_rejected_without_sending() {
    let (signals, network) = client(vec![]);
    let error = signals
        .bind(SignalBindOptions::new("inbox", 0, "task-a"))
        .await
        .expect_err("generation zero");
    assert_invalid_generation(&error, "signal.bind");
    assert!(network.requests().is_empty());
}

#[tokio::test]
async fn receive_generation_zero_is_rejected_without_sending() {
    let (signals, network) = client(vec![]);
    let error = signals
        .receive(SignalReceiveOptions::new("inbox", "approval").generation(0))
        .await
        .expect_err("generation zero");
    assert_invalid_generation(&error, "signal.receive");
    assert!(network.requests().is_empty());
}

#[tokio::test]
async fn context_signal_generation_zero_is_rejected_without_sending() {
    let (context, network) = context_for(vec![], "task-a", 7);

    let bind_error = context
        .signal_bind("inbox", 0)
        .await
        .expect_err("context bind generation zero");
    assert_invalid_generation(&bind_error, "signal.bind");

    let receive_error = context
        .signal_receive(SignalReceiveOptions::new("inbox", "approval").generation(0))
        .await
        .expect_err("context receive generation zero");
    assert_invalid_generation(&receive_error, "signal.receive");

    assert!(network.requests().is_empty());
}

#[tokio::test]
async fn receipt_returns_the_retained_receipt() {
    let (signals, network) = client(vec![reply(
        "signal.receipt",
        200,
        json!({"receipt": receipt(), "activeGeneration": 0}),
    )]);
    let outcome = signals
        .receipt("inbox", "approval", "m-1")
        .await
        .expect("receipt");
    assert_eq!(outcome.receipt.message_id, "m-1");
    assert_eq!(outcome.active_generation, 0);

    let requests = network.requests();
    assert_eq!(requests[0]["kind"], "signal.receipt");
    assert_eq!(
        requests[0]["data"],
        json!({"inbox": "inbox", "signal": "approval", "messageId": "m-1"})
    );
}

#[tokio::test]
async fn receipt_missing_is_a_status_only_not_found() {
    let (signals, _) = client(vec![reply("signal.receipt", 404, json!("not found"))]);
    let error = signals
        .receipt("inbox", "approval", "missing")
        .await
        .expect_err("missing");
    assert!(matches!(error, ClientError::ServerError { code: 404, .. }));
    assert!(error.data_code().is_none());
}

#[tokio::test]
async fn close_marks_the_inbox_terminal() {
    let (signals, network) = client(vec![reply(
        "signal.close",
        200,
        json!({"inbox": "inbox", "state": "terminal"}),
    )]);
    let outcome = signals.close("inbox").await.expect("close");
    assert_eq!(outcome.inbox, "inbox");
    assert_eq!(outcome.state, "terminal");

    let requests = network.requests();
    assert_eq!(requests[0]["kind"], "signal.close");
    assert_eq!(requests[0]["data"], json!({"inbox": "inbox"}));
}

#[tokio::test]
async fn close_missing_is_a_status_only_not_found() {
    let (signals, _) = client(vec![reply("signal.close", 404, json!("not found"))]);
    let error = signals.close("missing").await.expect_err("missing");
    assert!(matches!(error, ClientError::ServerError { code: 404, .. }));
}

#[tokio::test]
async fn malformed_success_payload_is_a_malformed_reply() {
    let (signals, _) = client(vec![reply("signal.send", 200, json!({"duplicate": false}))]);
    let error = signals
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect_err("missing receipt");
    assert!(matches!(error, ClientError::MalformedReply(_)));
}

fn context_for(replies: Vec<Json>, task_id: &str, version: i32) -> (Context, Arc<ScriptedNetwork>) {
    let network = Arc::new(ScriptedNetwork::new(replies));
    let transport = Arc::new(Transport::new(network.clone(), "test-origin"));
    let context = Context::new(
        task_id,
        version,
        0,
        Arc::new(EffectsCache::new()),
        Arc::new(ChildIdSequencer::new()),
        Arc::new(Registry::new()),
        transport,
        Arc::new(DependencyMap::new()),
    );
    (context, network)
}

#[tokio::test]
async fn context_signal_bind_uses_the_current_task_id() {
    let (context, network) = context_for(
        vec![reply(
            "signal.bind",
            200,
            json!({"inbox": "inbox", "activeGeneration": 2, "taskId": "task-a"}),
        )],
        "task-a",
        7,
    );
    let outcome = context.signal_bind("inbox", 2).await.expect("context bind");
    assert_eq!(outcome.active_generation, 2);

    let requests = network.requests();
    assert_eq!(
        requests[0]["data"],
        json!({"inbox": "inbox", "generation": 2, "taskId": "task-a"})
    );
}

#[tokio::test]
async fn context_signal_receive_fills_task_and_version() {
    let (context, network) = context_for(
        vec![reply(
            "signal.receive",
            200,
            json!({"message": null, "waiting": false, "replay": false, "activeGeneration": 1}),
        )],
        "task-a",
        7,
    );
    let outcome = context
        .signal_receive(
            SignalReceiveOptions::new("inbox", "approval")
                .generation(1)
                .cursor(0),
        )
        .await
        .expect("context receive");
    assert!(outcome.message.is_none());

    let requests = network.requests();
    assert_eq!(
        requests[0]["data"],
        json!({
            "inbox": "inbox",
            "signal": "approval",
            "taskId": "task-a",
            "version": 7,
            "generation": 1,
            "cursor": 0,
            "wait": false,
        })
    );
}

#[tokio::test]
async fn context_waiting_receive_returns_a_suspension() {
    let (context, _) = context_for(
        vec![reply(
            "signal.receive",
            200,
            json!({"message": null, "waiting": true, "replay": false, "activeGeneration": 1}),
        )],
        "task-a",
        7,
    );
    let error = context
        .signal_receive(
            SignalReceiveOptions::new("inbox", "approval")
                .generation(1)
                .cursor(0)
                .wait(true),
        )
        .await
        .expect_err("waiting receive suspends");
    match error {
        ClientError::NetworkError(error) => {
            assert!(error
                .to_string()
                .contains("task suspended waiting for signal"));
        }
        other => panic!("expected suspension, got {other:?}"),
    }
}
