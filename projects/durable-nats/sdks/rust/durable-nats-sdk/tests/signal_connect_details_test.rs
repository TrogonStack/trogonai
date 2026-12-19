//! Connect signal errors expose the same structured fields as NATS.

use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::signals::{SignalClient, SignalSendOptions};
use durable_nats_sdk::wire::VERSION;
use futures::Stream;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TYPED_CONFLICT_DETAIL: &str =
    "Cghjb25mbGljdBIRZGlmZmVyZW50IHBheWxvYWQaMQoFaW5ib3gSCGFwcHJvdmFsGgNtLTEgByoIYWNjZXB0ZWQyBGhhc2g4pA1Ae1AAWAIgASgDMgZ0YXNrLWE";

fn conflict_data() -> Value {
    json!({
        "code": "conflict",
        "message": "different payload",
        "receipt": {
            "inbox": "inbox",
            "signal": "approval",
            "messageId": "m-1",
            "sequence": 7,
            "state": "accepted",
            "payloadHash": "hash",
            "timeoutAt": 1700,
            "acceptedAt": 123,
            "deliveryCount": 0,
            "generation": 2,
        },
        "retryable": true,
        "activeGeneration": 3,
        "taskId": "task-a",
    })
}

fn header_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

fn content_length(headers: &str) -> usize {
    headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0)
}

async fn serve_once(status: u16, body: Value) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind Connect endpoint");
    let address = listener.local_addr().expect("endpoint address");
    let payload = body.to_string();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept request");
        let mut request = Vec::new();
        let mut chunk = [0u8; 2048];
        let body_start = loop {
            let count = socket.read(&mut chunk).await.expect("read request");
            if count == 0 {
                break None;
            }
            request.extend_from_slice(&chunk[..count]);
            if let Some(start) = header_end(&request) {
                let length = content_length(&String::from_utf8_lossy(&request[..start]));
                if request.len() >= start + length {
                    break Some(start);
                }
            }
        };
        assert!(body_start.is_some(), "complete HTTP request");
        let reason = match status {
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            _ => "Conflict",
        };
        let response = format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            payload.len(),
            payload
        );
        socket
            .write_all(response.as_bytes())
            .await
            .expect("write response");
    });
    (format!("http://{address}"), server)
}

fn connect_signals(http_url: String) -> SignalClient {
    let network = Arc::new(ConnectNetwork::new(
        "nats://127.0.0.1:1",
        "signal-test",
        http_url,
    ));
    SignalClient::new(Arc::new(Transport::new(network, "signal-test")))
}

fn nats_signals(data: Value) -> SignalClient {
    struct NatsError(Value);

    #[async_trait]
    impl Network for NatsError {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: Value = serde_json::from_str(&request_json)?;
            Ok(json!({
                "kind": "signal.send",
                "head": {
                    "corrId": request["head"]["corrId"],
                    "status": 409,
                    "version": VERSION,
                },
                "data": self.0,
            })
            .to_string())
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            unreachable!("signal error tests do not subscribe")
        }

        fn new_inbox(&self) -> String {
            "_INBOX.signal-test".to_owned()
        }
    }

    SignalClient::new(Arc::new(Transport::new(
        Arc::new(NatsError(data)),
        "signal-test",
    )))
}

fn structured(error: &ClientError) -> &Value {
    match error {
        ClientError::ServerReply { data, .. } => data,
        other => panic!("expected structured server reply, got {other:?}"),
    }
}

#[tokio::test]
async fn typed_connect_detail_preserves_code_receipt_retryable_and_generation() {
    let (http_url, server) = serve_once(
        409,
        json!({
            "code": "already_exists",
            "message": "formatted text that must not be needed",
            "details": [{
                "type": "durable_nats.v1.SignalErrorDetail",
                "value": TYPED_CONFLICT_DETAIL,
            }],
        }),
    )
    .await;

    let error = connect_signals(http_url)
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect_err("conflict");

    assert_eq!(
        structured(&error),
        &json!({
            "code": "conflict",
            "message": "different payload",
            "receipt": {
                "inbox": "inbox",
                "signal": "approval",
                "messageId": "m-1",
                "sequence": 7,
                "state": "accepted",
                "payloadHash": "hash",
                "timeoutAt": 1700,
                "acceptedAt": 123,
                "deliveryCount": 0,
                "generation": 2,
            },
            "retryable": true,
            "activeGeneration": 3,
            "taskId": "task-a",
        })
    );
    server.await.expect("Connect endpoint task");
}

#[tokio::test]
async fn structured_connect_and_nats_signal_errors_match() {
    let nats_error = nats_signals(json!({
        "code": "conflict",
        "message": "different payload",
        "receipt": conflict_data()["receipt"],
    }))
    .send(SignalSendOptions::new("inbox", "approval", "m-1"))
    .await
    .expect_err("NATS conflict");

    let (http_url, server) = serve_once(
        409,
        json!({
            "code": "already_exists",
            "message": "formatted text that must not be needed",
            "details": [{
                "type": "durable_nats.v1.SignalErrorDetail",
                "value": TYPED_CONFLICT_DETAIL,
            }],
        }),
    )
    .await;
    let connect_error = connect_signals(http_url)
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect_err("Connect conflict");

    let nats_data = structured(&nats_error);
    let connect_data = structured(&connect_error);
    assert_eq!(connect_data["code"], nats_data["code"]);
    assert_eq!(connect_data["message"], nats_data["message"]);
    assert_eq!(connect_data["receipt"], nats_data["receipt"]);
    server.await.expect("Connect endpoint task");
}

#[tokio::test]
async fn debug_detail_is_used_when_value_is_absent() {
    let (http_url, server) = serve_once(
        429,
        json!({
            "code": "resource_exhausted",
            "message": "formatted text that must not be needed",
            "details": [{
                "type": "type.googleapis.com/durable_nats.v1.SignalErrorDetail",
                "debug": {
                    "code": "inbox_full",
                    "message": "full",
                    "retryable": true,
                    "activeGeneration": 2,
                },
            }],
        }),
    )
    .await;

    let error = connect_signals(http_url)
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect_err("inbox full");

    assert_eq!(
        structured(&error),
        &json!({
            "code": "inbox_full",
            "message": "full",
            "retryable": true,
            "activeGeneration": 2,
        })
    );
    server.await.expect("Connect endpoint task");
}

#[tokio::test]
async fn signal_detail_status_mismatch_is_an_ambiguous_reply() {
    let (http_url, server) = serve_once(
        500,
        json!({
            "code": "internal",
            "message": "internal failure",
            "details": [{
                "type": "durable_nats.v1.SignalErrorDetail",
                "debug": {"code": "conflict", "message": "wrong status"},
            }],
        }),
    )
    .await;

    let error = connect_signals(http_url)
        .send(SignalSendOptions::new("inbox", "approval", "m-1"))
        .await
        .expect_err("mismatched detail status");

    assert!(matches!(error, ClientError::MalformedReply(_)), "{error:?}");
    assert!(error.is_ambiguous_reply());
    server.await.expect("Connect endpoint task");
}
