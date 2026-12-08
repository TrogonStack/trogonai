use crate::client::test_support::{RejectingClient, answer_of};
use crate::client::{Incoming, serve};
use crate::client_handler::ClientHandler;
use crate::nats::{ClientMethod, FlushClient, PublishClient};
use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, RequestPermissionRequest, RequestPermissionResponse, SessionNotification, SessionUpdate,
};
use agent_client_protocol::v1::schema::{ReleaseTerminalRequest, ReleaseTerminalResponse};
use async_nats::header::HeaderMap;
use async_trait::async_trait;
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
        &ClientMethod::TerminalRelease,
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
) -> agent_client_protocol::Result<ReleaseTerminalResponse> {
    answer_of(
        ClientMethod::TerminalRelease,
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
    crate::client::test_support::encode_wire_request("terminal/release", RequestId::Number(1), params)
}

struct MockClient;

impl MockClient {
    fn new() -> Self {
        Self
    }
}

#[async_trait]
impl ClientHandler for MockClient {
    async fn session_notification(&self, _: SessionNotification) -> agent_client_protocol::Result<()> {
        Ok(())
    }

    async fn request_permission(
        &self,
        _: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        Err(agent_client_protocol::Error::new(
            -32603,
            "not implemented in test mock",
        ))
    }

    async fn release_terminal(
        &self,
        _: ReleaseTerminalRequest,
    ) -> agent_client_protocol::Result<ReleaseTerminalResponse> {
        Ok(ReleaseTerminalResponse::new())
    }
}

struct FailingClient;

#[async_trait]
impl ClientHandler for FailingClient {
    async fn session_notification(&self, _: SessionNotification) -> agent_client_protocol::Result<()> {
        Ok(())
    }

    async fn request_permission(
        &self,
        _: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        Err(agent_client_protocol::Error::new(
            -32603,
            "not implemented in test mock",
        ))
    }

    async fn release_terminal(
        &self,
        _: ReleaseTerminalRequest,
    ) -> agent_client_protocol::Result<ReleaseTerminalResponse> {
        Err(agent_client_protocol::Error::new(
            -32603,
            "mock release_terminal failure",
        ))
    }
}

#[tokio::test]
async fn handle_success_publishes_response_to_reply_subject() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let request = ReleaseTerminalRequest::new("sess-1", "term-001");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "sess-1").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn handle_no_reply_does_not_publish() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let request = ReleaseTerminalRequest::new("sess-1", "term-001");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, None, &nats, "sess-1").await;

    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn handle_invalid_payload_publishes_error_reply() {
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
    assert!(
        published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_some(),
        "malformed JSON should publish an error reply"
    );
}

#[tokio::test]
async fn handle_invalid_params_publishes_invalid_params_error() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let payload = br#"{"id":1,"method":"terminal/release","params":{}}"#;

    handle(
        &empty_headers(),
        payload.as_slice(),
        &client,
        Some("_INBOX.err"),
        &nats,
        "sess-1",
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    let published_headers = nats.published_headers()[0].clone();
    assert_eq!(
        published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).unwrap().as_str(),
        "-32602",
        "valid JSON with invalid params should return InvalidParams (-32602)"
    );
}

#[tokio::test]
async fn handle_client_error_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = FailingClient;
    let request = ReleaseTerminalRequest::new("sess-1", "term-001");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "sess-1").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_session_id_mismatch_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let request = ReleaseTerminalRequest::new("sess-b", "term-001");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "sess-a").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_success_publish_failure_exercises_error_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_publish();
    let client = MockClient::new();
    let request = ReleaseTerminalRequest::new("sess-1", "term-001");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "sess-1").await;

    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn handle_success_flush_failure_exercises_warn_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_flush();
    let client = MockClient::new();
    let request = ReleaseTerminalRequest::new("sess-1", "term-001");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "sess-1").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn error_code_and_message_invalid_request_returns_invalid_params() {
    let error = forward_to_client(&empty_headers(), b"not json", &MockClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(
        error.message.starts_with("Invalid terminal/release request: "),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn error_code_and_message_client_error_preserves_code_and_message() {
    let (headers, payload) = make_wire_request(&ReleaseTerminalRequest::new("sess-1", "term-001"));
    let client = RejectingClient::new(ErrorCode::INVALID_PARAMS, "params is null");
    let error = forward_to_client(&headers, &payload, &client, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "params is null");
}

#[tokio::test]
async fn error_code_and_message_client_error_preserves_client_code() {
    let (headers, payload) = make_wire_request(&ReleaseTerminalRequest::new("sess-1", "term-001"));
    let client = RejectingClient::new(ErrorCode::INVALID_PARAMS, "denied");
    let error = forward_to_client(&headers, &payload, &client, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "denied");
}

#[tokio::test]
async fn terminal_release_error_reply_text() {
    let (headers, payload) = make_wire_request(&ReleaseTerminalRequest::new("sess-1", "term-001"));
    let mismatch = forward_to_client(&headers, &payload, &MockClient, "sess-other")
        .await
        .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(
        mismatch.message,
        "params.sessionId (sess-1) does not match subject session id (sess-other)"
    );
    let failed = forward_to_client(&headers, &payload, &FailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.message, "mock release_terminal failure");
}

#[tokio::test]
async fn terminal_release_error_reply_code() {
    let invalid = forward_to_client(&empty_headers(), b"not json", &MockClient, "sess-1")
        .await
        .unwrap_err();
    assert!(
        invalid.message.starts_with("Invalid terminal/release request: "),
        "{}",
        invalid.message
    );
    let (headers, payload) = make_wire_request(&ReleaseTerminalRequest::new("sess-1", "term-001"));
    let failed = forward_to_client(&headers, &payload, &FailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.code, ErrorCode::INTERNAL_ERROR);
}

#[tokio::test]
async fn mock_client_session_notification_returns_ok() {
    let client = MockClient::new();
    let notification = SessionNotification::new(
        "sess-1",
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("hi"))),
    );
    let result = client.session_notification(notification).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn failing_client_session_notification_returns_ok() {
    let client = FailingClient;
    let notification = SessionNotification::new(
        "sess-1",
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("hi"))),
    );
    let result = client.session_notification(notification).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn mock_client_request_permission_returns_err() {
    let client = MockClient::new();
    let req: RequestPermissionRequest = serde_json::from_value(serde_json::json!({
        "sessionId": "sess-1",
        "toolCall": { "toolCallId": "call-1" },
        "options": []
    }))
    .unwrap();
    let result = client.request_permission(req).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn failing_client_request_permission_returns_err() {
    let client = FailingClient;
    let req: RequestPermissionRequest = serde_json::from_value(serde_json::json!({
        "sessionId": "sess-1",
        "toolCall": { "toolCallId": "call-1" },
        "options": []
    }))
    .unwrap();
    let result = client.request_permission(req).await;
    assert!(result.is_err());
}
