use crate::client::test_support::{RejectingClient, answer_of};
use crate::client::{Incoming, serve};
use crate::client_handler::ClientHandler;
use crate::nats::{ClientMethod, FlushClient, PublishClient};
use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, CreateTerminalRequest, CreateTerminalResponse, RequestPermissionRequest,
    RequestPermissionResponse, SessionNotification, SessionUpdate,
};
use async_nats::header::HeaderMap;
use async_trait::async_trait;
use jsonrpc_nats::RequestId;
use trogon_nats::MockNatsClient;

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
        &ClientMethod::TerminalCreate,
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
) -> agent_client_protocol::Result<CreateTerminalResponse> {
    answer_of(
        ClientMethod::TerminalCreate,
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
    crate::client::test_support::encode_wire_request("terminal/create", RequestId::Number(1), params)
}

struct MockClient {
    terminal_id: String,
}

impl MockClient {
    fn new(terminal_id: &str) -> Self {
        Self {
            terminal_id: terminal_id.to_string(),
        }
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

    async fn create_terminal(&self, _: CreateTerminalRequest) -> agent_client_protocol::Result<CreateTerminalResponse> {
        Ok(CreateTerminalResponse::new(self.terminal_id.clone()))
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

    async fn create_terminal(&self, _: CreateTerminalRequest) -> agent_client_protocol::Result<CreateTerminalResponse> {
        Err(agent_client_protocol::Error::new(
            -32603,
            "mock create_terminal failure",
        ))
    }
}

#[tokio::test]
async fn handle_success_publishes_response_to_reply_subject() {
    let nats = MockNatsClient::new();
    let client = MockClient::new("term-001");
    let request = CreateTerminalRequest::new("sess-1", "echo hello");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "sess-1").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn handle_no_reply_does_not_publish() {
    let nats = MockNatsClient::new();
    let client = MockClient::new("term-001");
    let request = CreateTerminalRequest::new("sess-1", "echo hello");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, None, &nats, "sess-1").await;

    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn handle_invalid_payload_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new("term-001");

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
}

#[tokio::test]
async fn handle_client_error_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = FailingClient;
    let request = CreateTerminalRequest::new("sess-1", "echo hello");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "sess-1").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn error_code_and_message_invalid_request_returns_invalid_params() {
    let error = forward_to_client(&empty_headers(), b"not json", &MockClient::new("term-001"), "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(
        error
            .message
            .starts_with("Invalid terminal/create request: Invalid terminal/create request: "),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn error_code_and_message_client_error_preserves_client_code() {
    let (headers, payload) = make_wire_request(&CreateTerminalRequest::new("sess-1", "echo hello"));
    let client = RejectingClient::new(ErrorCode::INVALID_PARAMS, "file not found");
    let error = forward_to_client(&headers, &payload, &client, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "file not found");
}

#[tokio::test]
async fn error_code_and_message_client_error_preserves_other_code() {
    let (headers, payload) = make_wire_request(&CreateTerminalRequest::new("sess-1", "echo hello"));
    let client = RejectingClient::new(ErrorCode::INTERNAL_ERROR, "internal");
    let error = forward_to_client(&headers, &payload, &client, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
    assert_eq!(error.message, "internal");
}

#[tokio::test]
async fn forward_to_client_params_none_returns_invalid_request() {
    let client = MockClient::new("term-001");
    let headers = empty_headers();
    let payload = b"{}";

    let result = forward_to_client(&headers, payload, &client, "sess-1").await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn forward_to_client_session_id_mismatch_returns_invalid_request() {
    let client = MockClient::new("term-001");
    let (headers, payload) = make_wire_request(&CreateTerminalRequest::new("sess-b", "echo hello"));

    let result = forward_to_client(&headers, &payload, &client, "sess-a").await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn handle_session_id_mismatch_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new("term-001");
    let request = CreateTerminalRequest::new("sess-b", "echo hello");
    let (headers, payload) = make_wire_request(&request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "sess-a").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn terminal_create_error_reply_text() {
    let (headers, payload) = make_wire_request(&CreateTerminalRequest::new("sess-1", "echo hello"));
    let mismatch = forward_to_client(&headers, &payload, &MockClient::new("term-001"), "sess-other")
        .await
        .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(
        mismatch.message,
        "Invalid terminal/create request: params.sessionId (sess-1) does not match subject session id (sess-other)"
    );
    let failed = forward_to_client(&headers, &payload, &FailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.message, "mock create_terminal failure");
}

#[tokio::test]
async fn terminal_create_error_reply_code() {
    let invalid = forward_to_client(&empty_headers(), b"not json", &MockClient::new("term-001"), "sess-1")
        .await
        .unwrap_err();
    assert!(
        invalid
            .message
            .starts_with("Invalid terminal/create request: Invalid terminal/create request: "),
        "{}",
        invalid.message
    );
    let (headers, payload) = make_wire_request(&CreateTerminalRequest::new("sess-1", "echo hello"));
    let failed = forward_to_client(&headers, &payload, &FailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.code, ErrorCode::INTERNAL_ERROR);
}

#[tokio::test]
async fn mock_client_session_notification_returns_ok() {
    let client = MockClient::new("term-001");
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
    let client = MockClient::new("term-001");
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
