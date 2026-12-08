use crate::client::test_support::{RejectingClient, answer_of};
use crate::client::{Incoming, serve};
use crate::client_handler::ClientHandler;
use crate::nats::{ClientMethod, FlushClient, PublishClient};
use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::RequestPermissionRequest;
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, PermissionOption, PermissionOptionKind, RequestPermissionOutcome,
    RequestPermissionResponse, SessionNotification, SessionUpdate, ToolCallUpdate, ToolCallUpdateFields,
};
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
        &ClientMethod::SessionRequestPermission,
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
) -> agent_client_protocol::Result<RequestPermissionResponse> {
    answer_of(
        ClientMethod::SessionRequestPermission,
        headers,
        payload,
        client,
        session_id,
        TIMEOUT,
    )
    .await
}

struct MockClient {
    outcome: RequestPermissionOutcome,
}

impl MockClient {
    fn new(outcome: RequestPermissionOutcome) -> Self {
        Self { outcome }
    }
}

#[async_trait::async_trait]
impl ClientHandler for MockClient {
    async fn session_notification(&self, _: SessionNotification) -> agent_client_protocol::Result<()> {
        Ok(())
    }

    async fn request_permission(
        &self,
        _: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        Ok(RequestPermissionResponse::new(self.outcome.clone()))
    }
}

struct FailingClient;

#[async_trait::async_trait]
impl ClientHandler for FailingClient {
    async fn session_notification(&self, _: SessionNotification) -> agent_client_protocol::Result<()> {
        Ok(())
    }

    async fn request_permission(
        &self,
        _: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        Err(agent_client_protocol::Error::new(
            i32::from(ErrorCode::INVALID_PARAMS),
            "permission denied",
        ))
    }
}

fn make_wire_request(request: RequestPermissionRequest) -> (HeaderMap, Vec<u8>) {
    crate::client::test_support::encode_wire_request("session/request_permission", RequestId::Number(1), &request)
}

fn empty_headers() -> HeaderMap {
    HeaderMap::new()
}

fn sample_request() -> RequestPermissionRequest {
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    RequestPermissionRequest::new("sess-1", tool_call, vec![])
}

#[tokio::test]
async fn mock_client_session_notification_returns_ok() {
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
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
async fn request_permission_forwards_request_and_returns_response() {
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let options = vec![PermissionOption::new(
        "allow-once",
        "Allow once",
        PermissionOptionKind::AllowOnce,
    )];
    let request = RequestPermissionRequest::new("session-001", tool_call, options);
    let (headers, payload) = make_wire_request(request);

    let result = forward_to_client(&headers, &payload, &client, "session-001").await;
    assert!(result.is_ok());
    let response = result.unwrap();
    assert_eq!(response.outcome, RequestPermissionOutcome::Cancelled);
}

#[tokio::test]
async fn request_permission_returns_error_when_payload_is_invalid_json() {
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
    let result = forward_to_client(&empty_headers(), b"not json", &client, "session-001").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn request_permission_returns_client_error_when_client_fails() {
    let client = FailingClient;
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let request = RequestPermissionRequest::new("session-001", tool_call, vec![]);
    let (headers, payload) = make_wire_request(request);

    let result = forward_to_client(&headers, &payload, &client, "session-001").await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (ErrorCode::INVALID_PARAMS, "permission denied")
    );
}

#[tokio::test]
async fn request_permission_returns_invalid_request_when_params_missing() {
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
    let result = forward_to_client(&empty_headers(), b"{}", &client, "session-001").await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn request_permission_returns_invalid_request_when_session_id_mismatch() {
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let request = RequestPermissionRequest::new("session-other", tool_call, vec![]);
    let (headers, payload) = make_wire_request(request);

    let result = forward_to_client(&headers, &payload, &client, "session-001").await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn error_code_and_message_invalid_request_returns_invalid_params() {
    let error = forward_to_client(
        &empty_headers(),
        b"not json",
        &MockClient::new(RequestPermissionOutcome::Cancelled),
        "sess-1",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(
        error.message.starts_with("Invalid request_permission request: "),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn error_code_and_message_client_error_preserves_client_code() {
    let (headers, payload) = make_wire_request(sample_request());
    let client = RejectingClient::new(ErrorCode::INVALID_PARAMS, "denied");
    let error = forward_to_client(&headers, &payload, &client, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "denied");
}

#[tokio::test]
async fn request_permission_error_reply_text() {
    let (headers, payload) = make_wire_request(sample_request());
    let mismatch = forward_to_client(
        &headers,
        &payload,
        &MockClient::new(RequestPermissionOutcome::Cancelled),
        "sess-other",
    )
    .await
    .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(
        mismatch.message,
        "Invalid request_permission request: params.sessionId (sess-1) does not match subject session id (sess-other)"
    );
    let failed = forward_to_client(&headers, &payload, &FailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.message, "permission denied");
}

#[tokio::test]
async fn request_permission_error_reply_code() {
    let invalid = forward_to_client(
        &empty_headers(),
        b"not json",
        &MockClient::new(RequestPermissionOutcome::Cancelled),
        "sess-1",
    )
    .await
    .unwrap_err();
    assert!(
        invalid.message.starts_with("Invalid request_permission request: "),
        "{}",
        invalid.message
    );
    let (headers, payload) = make_wire_request(sample_request());
    let failed = forward_to_client(&headers, &payload, &FailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn handle_success_publishes_response_to_reply_subject() {
    let nats = MockNatsClient::new();
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let request = RequestPermissionRequest::new("session-001", tool_call, vec![]);
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "session-001").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn handle_no_reply_does_not_publish() {
    let nats = MockNatsClient::new();
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let request = RequestPermissionRequest::new("session-001", tool_call, vec![]);
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, None, &nats, "session-001").await;

    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn handle_session_id_mismatch_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let request = RequestPermissionRequest::new("session-other", tool_call, vec![]);
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "session-001").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_invalid_payload_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);

    handle(
        &empty_headers(),
        b"not json",
        &client,
        Some("_INBOX.err"),
        &nats,
        "session-001",
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_client_error_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = FailingClient;
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let request = RequestPermissionRequest::new("session-001", tool_call, vec![]);
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "session-001").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_success_flush_failure_exercises_warn_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_flush();
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let request = RequestPermissionRequest::new("session-001", tool_call, vec![]);
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "session-001").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn handle_success_publish_failure_exercises_error_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_publish();
    let client = MockClient::new(RequestPermissionOutcome::Cancelled);
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let request = RequestPermissionRequest::new("session-001", tool_call, vec![]);
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "session-001").await;

    assert!(nats.published_messages().is_empty());
}
