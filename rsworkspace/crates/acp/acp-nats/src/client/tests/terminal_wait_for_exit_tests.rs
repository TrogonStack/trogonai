use super::{MockClient, TerminalWaitForExitFailingClient, TerminalWaitForExitTimeoutClient};
use crate::client::test_support::{RejectingClient, answer_of};
use crate::client::{Incoming, serve};
use crate::client_handler::ClientHandler;
use crate::nats::{ClientMethod, FlushClient, PublishClient};
use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::{WaitForTerminalExitRequest, WaitForTerminalExitResponse};
use async_nats::header::HeaderMap;
use jsonrpc_nats::RequestId;
use std::time::Duration;
use trogon_nats::{AdvancedMockNatsClient, MockNatsClient};

async fn handle<N: PublishClient + FlushClient, C: ClientHandler + Sync>(
    headers: &HeaderMap,
    payload: &[u8],
    client: &C,
    reply: Option<&str>,
    nats: &N,
    session_id: &str,
    timeout: Duration,
) {
    serve(
        nats,
        client,
        &ClientMethod::TerminalWaitForExit,
        &Incoming {
            session_id,
            headers,
            payload,
            reply,
        },
        timeout,
    )
    .await;
}

async fn forward_to_client<C: ClientHandler + Sync>(
    headers: &HeaderMap,
    payload: &[u8],
    client: &C,
    timeout: Duration,
) -> agent_client_protocol::Result<WaitForTerminalExitResponse> {
    answer_of(
        ClientMethod::TerminalWaitForExit,
        headers,
        payload,
        client,
        "sess-1",
        timeout,
    )
    .await
}

fn empty_headers() -> HeaderMap {
    HeaderMap::new()
}

fn make_wire_request<T: serde::Serialize>(params: &T) -> (HeaderMap, Vec<u8>) {
    crate::client::test_support::encode_wire_request("terminal/wait_for_exit", RequestId::Number(1), params)
}

fn sample_request() -> WaitForTerminalExitRequest {
    WaitForTerminalExitRequest::new("sess-1", "term-001")
}

#[tokio::test]
async fn handle_success_publishes_response_to_reply_subject() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let request = sample_request();
    let (headers, payload) = make_wire_request(&request);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.reply"),
        &nats,
        "sess-1",
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
    let published_headers = nats.published_headers()[0].clone();
    assert_eq!(published_headers.get(jsonrpc_nats::HEADER_ID).unwrap().as_str(), "1");
    assert!(published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_none());
}

#[tokio::test]
async fn handle_no_reply_does_not_call_client_or_publish() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let request = sample_request();
    let (headers, payload) = make_wire_request(&request);

    handle(
        &headers,
        &payload,
        &client,
        None,
        &nats,
        "sess-1",
        Duration::from_secs(5),
    )
    .await;

    assert!(nats.published_messages().is_empty());
    assert_eq!(client.wait_for_terminal_exit_call_count(), 0);
}

#[tokio::test]
async fn handle_malformed_json_publishes_parse_error() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();

    handle(
        &empty_headers(),
        b"not json",
        &client,
        Some("_INBOX.err"),
        &nats,
        "sess-1",
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    let published_headers = nats.published_headers()[0].clone();
    assert!(published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_some());
}

#[tokio::test]
async fn handle_invalid_params_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let payload = br#"{"id":1,"method":"terminal/wait_for_exit","params":{}}"#;

    handle(
        &empty_headers(),
        payload,
        &client,
        Some("_INBOX.err"),
        &nats,
        "sess-1",
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_params_null_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let payload = br#"{"id":1,"method":"terminal/wait_for_exit","params":null}"#;

    handle(
        &empty_headers(),
        payload,
        &client,
        Some("_INBOX.err"),
        &nats,
        "sess-1",
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_session_id_mismatch_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let request = sample_request();
    let (headers, payload) = make_wire_request(&request);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.err"),
        &nats,
        "sess-a",
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    assert_eq!(client.wait_for_terminal_exit_call_count(), 0);
}

#[tokio::test]
async fn handle_client_error_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = TerminalWaitForExitFailingClient;
    let request = sample_request();
    let (headers, payload) = make_wire_request(&request);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.err"),
        &nats,
        "sess-1",
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    let published_headers = nats.published_headers()[0].clone();
    assert!(published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_some());
    let payloads = nats.published_payloads();
    let body: serde_json::Value = serde_json::from_slice(payloads[0].as_ref()).unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("mock wait_for_terminal_exit failure")
    );
}

#[tokio::test]
async fn handle_timeout_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = TerminalWaitForExitTimeoutClient;
    let request = sample_request();
    let (headers, payload) = make_wire_request(&request);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.err"),
        &nats,
        "sess-1",
        Duration::from_millis(10),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    let published_headers = nats.published_headers()[0].clone();
    assert!(published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_some());
}

#[tokio::test]
async fn handle_success_publish_failure_exercises_error_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_publish();
    let client = MockClient::new();
    let request = sample_request();
    let (headers, payload) = make_wire_request(&request);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.reply"),
        &nats,
        "sess-1",
        Duration::from_secs(5),
    )
    .await;

    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn handle_success_flush_failure_exercises_warn_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_flush();
    let client = MockClient::new();
    let request = sample_request();
    let (headers, payload) = make_wire_request(&request);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.reply"),
        &nats,
        "sess-1",
        Duration::from_secs(5),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn error_code_and_message_invalid_params() {
    let (headers, payload) = make_wire_request(&WaitForTerminalExitRequest::new("sess-other", "term-001"));
    let error = forward_to_client(&headers, &payload, &MockClient::new(), Duration::from_secs(5))
        .await
        .unwrap_err();
    assert_eq!(i32::from(error.code), -32602);
    assert_eq!(
        error.message,
        "params.sessionId (sess-other) does not match subject session id (sess-1)"
    );
}

#[tokio::test]
async fn error_code_and_message_timed_out() {
    let (headers, payload) = make_wire_request(&sample_request());
    let error = forward_to_client(
        &headers,
        &payload,
        &TerminalWaitForExitTimeoutClient,
        Duration::from_millis(10),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
    assert_eq!(error.message, "Timed out waiting for terminal exit");
}

#[tokio::test]
async fn error_code_and_message_client_error() {
    let (headers, payload) = make_wire_request(&sample_request());
    let client = RejectingClient::new(ErrorCode::INTERNAL_ERROR, "client failed");
    let error = forward_to_client(&headers, &payload, &client, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
    assert_eq!(error.message, "client failed");
}

#[tokio::test]
async fn terminal_wait_for_exit_error_reply_text() {
    let (headers, payload) = make_wire_request(&sample_request());
    let timed_out = forward_to_client(
        &headers,
        &payload,
        &TerminalWaitForExitTimeoutClient,
        Duration::from_millis(10),
    )
    .await
    .unwrap_err();
    assert_eq!(timed_out.message, "Timed out waiting for terminal exit");
    let invalid = forward_to_client(
        &empty_headers(),
        b"not json",
        &MockClient::new(),
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert!(invalid.message.starts_with("Invalid terminal/wait_for_exit request: "));
}

#[tokio::test]
async fn terminal_wait_for_exit_error_reply_code() {
    let (headers, payload) = make_wire_request(&sample_request());
    let failed = forward_to_client(
        &headers,
        &payload,
        &TerminalWaitForExitFailingClient,
        Duration::from_secs(5),
    )
    .await
    .unwrap_err();
    assert_eq!(failed.code, ErrorCode::INTERNAL_ERROR);
    assert!(failed.data.is_none());
}
