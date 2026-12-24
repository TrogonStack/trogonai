use super::{MockClient, TerminalKillFailingClient};
use crate::client::test_support::{RejectingClient, answer_of};
use crate::client::{Incoming, serve};
use crate::client_handler::ClientHandler;
use crate::nats::{ClientMethod, FlushClient, PublishClient};
use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::{KillTerminalRequest, KillTerminalResponse};
use async_nats::header::HeaderMap;
use jsonrpc_nats::RequestId;
use trogon_nats::{AdvancedMockNatsClient, MockNatsClient};

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

async fn handle<N: PublishClient + FlushClient, C: ClientHandler + Sync>(
    headers: &HeaderMap,
    payload: &[u8],
    client: &C,
    reply: Option<&str>,
    nats: &N,
    session_id: &str,
) {
    serve(
        nats,
        client,
        &ClientMethod::TerminalKill,
        &Incoming {
            session_id,
            headers,
            payload,
            reply,
        },
        TIMEOUT,
    )
    .await;
}

async fn forward_to_client<C: ClientHandler + Sync>(
    headers: &HeaderMap,
    payload: &[u8],
    client: &C,
    session_id: &str,
) -> agent_client_protocol::Result<KillTerminalResponse> {
    answer_of(
        ClientMethod::TerminalKill,
        headers,
        payload,
        client,
        session_id,
        TIMEOUT,
    )
    .await
}

fn empty_headers() -> HeaderMap {
    HeaderMap::new()
}

fn make_wire_request<T: serde::Serialize>(params: &T) -> (HeaderMap, Vec<u8>) {
    crate::client::test_support::encode_wire_request("terminal/kill", RequestId::Number(1), params)
}

#[tokio::test]
async fn handle_success_publishes_response_to_reply_subject() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let request = KillTerminalRequest::new(
        agent_client_protocol::v1::schema::SessionId::from("sess-1"),
        "term-001".to_string(),
    );
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "sess-1").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
    let published_headers = nats.published_headers()[0].clone();
    assert_eq!(published_headers.get(jsonrpc_nats::HEADER_ID).unwrap().as_str(), "1");
    assert!(published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_none());
}

#[tokio::test]
async fn handle_no_reply_does_not_call_client_or_publish() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let request = KillTerminalRequest::new(
        agent_client_protocol::v1::schema::SessionId::from("sess-1"),
        "term-001".to_string(),
    );
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, None, &nats, "sess-1").await;

    assert!(nats.published_messages().is_empty());
    assert_eq!(client.kill_terminal_call_count(), 0);
}

#[tokio::test]
async fn handle_invalid_json_publishes_parse_error() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();

    handle(
        &empty_headers(),
        b"not json",
        &client,
        Some("_INBOX.err"),
        &nats,
        "sess-1",
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    let published_headers = nats.published_headers()[0].clone();
    assert!(published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_some());
}

#[tokio::test]
async fn handle_session_id_mismatch_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let request = KillTerminalRequest::new(
        agent_client_protocol::v1::schema::SessionId::from("sess-b"),
        "term-001".to_string(),
    );
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "sess-a").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_client_error_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = TerminalKillFailingClient;
    let request = KillTerminalRequest::new(
        agent_client_protocol::v1::schema::SessionId::from("sess-1"),
        "term-001".to_string(),
    );
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "sess-1").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    let published_headers = nats.published_headers()[0].clone();
    assert!(published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_some());
    let payloads = nats.published_payloads();
    let body: serde_json::Value = serde_json::from_slice(payloads[0].as_ref()).unwrap();
    assert_eq!(body["error"]["message"], "mock kill_terminal failure");
}

#[tokio::test]
async fn handle_success_publish_failure_exercises_error_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_publish();
    let client = MockClient::new();
    let request = KillTerminalRequest::new(
        agent_client_protocol::v1::schema::SessionId::from("sess-1"),
        "term-001".to_string(),
    );
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "sess-1").await;

    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn handle_success_flush_failure_exercises_warn_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_flush();
    let client = MockClient::new();
    let request = KillTerminalRequest::new(
        agent_client_protocol::v1::schema::SessionId::from("sess-1"),
        "term-001".to_string(),
    );
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "sess-1").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn error_code_and_message_client_error_preserves_client_code() {
    let (headers, payload) = make_wire_request(&KillTerminalRequest::new("sess-1", "term-001"));
    let client = RejectingClient::new(ErrorCode::INVALID_PARAMS, "bad terminal id");
    let error = forward_to_client(&headers, &payload, &client, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "bad terminal id");
}

#[tokio::test]
async fn error_code_and_message_invalid_params() {
    let error = forward_to_client(&empty_headers(), b"not json", &MockClient::new(), "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(
        error.message.starts_with("Invalid terminal/kill request: "),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn terminal_kill_error_reply_text() {
    let (headers, payload) = make_wire_request(&KillTerminalRequest::new("sess-1", "term-001"));
    let mismatch = forward_to_client(&headers, &payload, &MockClient::new(), "sess-other")
        .await
        .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(
        mismatch.message,
        "params.sessionId (sess-1) does not match subject session id (sess-other)"
    );
    let failed = forward_to_client(&headers, &payload, &TerminalKillFailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.message, "mock kill_terminal failure");
}

#[tokio::test]
async fn terminal_kill_error_reply_code() {
    let invalid = forward_to_client(&empty_headers(), b"not json", &MockClient::new(), "sess-1")
        .await
        .unwrap_err();
    assert!(
        invalid.message.starts_with("Invalid terminal/kill request: "),
        "{}",
        invalid.message
    );
    let (headers, payload) = make_wire_request(&KillTerminalRequest::new("sess-1", "term-001"));
    let failed = forward_to_client(&headers, &payload, &TerminalKillFailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.code, ErrorCode::INTERNAL_ERROR);
}
