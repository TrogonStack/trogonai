use crate::client::test_support::{RejectingClient, answer_of};
use crate::client::{Incoming, serve};
use crate::client_handler::ClientHandler;
use crate::nats::{ClientMethod, FlushClient, PublishClient};
use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, ElicitationAcceptAction, ElicitationFormMode, ElicitationRequestScope,
    ElicitationSchema, ElicitationSessionScope, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SessionNotification, SessionUpdate,
};
use agent_client_protocol::v1::schema::{CreateElicitationRequest, CreateElicitationResponse};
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
        &ClientMethod::ElicitationCreate,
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
) -> agent_client_protocol::Result<CreateElicitationResponse> {
    answer_of(
        ClientMethod::ElicitationCreate,
        headers,
        payload,
        client,
        session_id,
        TIMEOUT,
    )
    .await
}

struct MockClient {
    action: ElicitationAcceptAction,
}

impl MockClient {
    fn new(action: ElicitationAcceptAction) -> Self {
        Self { action }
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
        Ok(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled))
    }

    async fn elicitation_create(
        &self,
        _: CreateElicitationRequest,
    ) -> agent_client_protocol::Result<CreateElicitationResponse> {
        Ok(CreateElicitationResponse::new(self.action.clone()))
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
        Ok(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled))
    }

    async fn elicitation_create(
        &self,
        _: CreateElicitationRequest,
    ) -> agent_client_protocol::Result<CreateElicitationResponse> {
        Err(agent_client_protocol::Error::new(
            i32::from(ErrorCode::INVALID_PARAMS),
            "elicitation declined",
        ))
    }
}

fn session_scoped_request(session_id: &'static str) -> CreateElicitationRequest {
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(session_id), ElicitationSchema::new());
    CreateElicitationRequest::new(mode, "Please provide input")
}

fn request_scoped_request() -> CreateElicitationRequest {
    let mode = ElicitationFormMode::new(
        ElicitationRequestScope::new(agent_client_protocol::v1::schema::RequestId::from(7i64)),
        ElicitationSchema::new(),
    );
    CreateElicitationRequest::new(mode, "Please authenticate")
}

fn make_wire_request(request: CreateElicitationRequest) -> (HeaderMap, Vec<u8>) {
    crate::client::test_support::encode_wire_request("elicitation/create", RequestId::Number(1), &request)
}

fn empty_headers() -> HeaderMap {
    HeaderMap::new()
}

#[tokio::test]
async fn mock_client_session_notification_returns_ok() {
    let client = MockClient::new(ElicitationAcceptAction::new());
    let notification = SessionNotification::new(
        "sess-1",
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("hi"))),
    );
    let result = client.session_notification(notification).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn elicitation_create_forwards_session_scoped_request_and_returns_response() {
    let client = MockClient::new(ElicitationAcceptAction::new());
    let request = session_scoped_request("session-001");
    let (headers, payload) = make_wire_request(request);

    let result = forward_to_client(&headers, &payload, &client, "session-001").await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn elicitation_create_forwards_request_scoped_request_without_session_check() {
    let client = MockClient::new(ElicitationAcceptAction::new());
    let request = request_scoped_request();
    let (headers, payload) = make_wire_request(request);

    let result = forward_to_client(&headers, &payload, &client, "session-001").await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn elicitation_create_returns_error_when_payload_is_invalid_json() {
    let client = MockClient::new(ElicitationAcceptAction::new());
    let result = forward_to_client(&empty_headers(), b"not json", &client, "session-001").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn elicitation_create_returns_client_error_when_client_fails() {
    let client = FailingClient;
    let request = session_scoped_request("session-001");
    let (headers, payload) = make_wire_request(request);

    let result = forward_to_client(&headers, &payload, &client, "session-001").await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (ErrorCode::INVALID_PARAMS, "elicitation declined")
    );
}

#[tokio::test]
async fn elicitation_create_returns_invalid_request_when_params_missing() {
    let client = MockClient::new(ElicitationAcceptAction::new());
    let result = forward_to_client(&empty_headers(), b"{}", &client, "session-001").await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn elicitation_create_returns_session_mismatch_when_session_id_differs() {
    let client = MockClient::new(ElicitationAcceptAction::new());
    let request = session_scoped_request("session-other");
    let (headers, payload) = make_wire_request(request);

    let result = forward_to_client(&headers, &payload, &client, "session-001").await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(
        error.message.contains("(session-other)") && error.message.contains("(session-001)"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn error_code_and_message_invalid_request_returns_invalid_params() {
    let error = forward_to_client(
        &empty_headers(),
        b"not json",
        &MockClient::new(ElicitationAcceptAction::new()),
        "sess-1",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(
        error.message.starts_with("Invalid elicitation/create request: "),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn error_code_and_message_session_mismatch_returns_invalid_params() {
    let (headers, payload) = make_wire_request(session_scoped_request("session-other"));
    let client = MockClient::new(ElicitationAcceptAction::new());
    let error = forward_to_client(&headers, &payload, &client, "session-001")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(
        error.message,
        "scope.sessionId (session-other) does not match subject session id (session-001)"
    );
}

#[tokio::test]
async fn error_code_and_message_client_error_preserves_client_code() {
    let (headers, payload) = make_wire_request(session_scoped_request("sess-1"));
    let client = RejectingClient::new(ErrorCode::INVALID_PARAMS, "denied");
    let error = forward_to_client(&headers, &payload, &client, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "denied");
}

#[tokio::test]
async fn elicitation_create_error_reply_text() {
    let (headers, payload) = make_wire_request(session_scoped_request("sess-1"));
    let mismatch = forward_to_client(
        &headers,
        &payload,
        &MockClient::new(ElicitationAcceptAction::new()),
        "sess-other",
    )
    .await
    .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(
        mismatch.message,
        "scope.sessionId (sess-1) does not match subject session id (sess-other)"
    );
    let failed = forward_to_client(&headers, &payload, &FailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.message, "elicitation declined");
}

#[tokio::test]
async fn elicitation_create_error_reply_code() {
    let invalid = forward_to_client(
        &empty_headers(),
        b"not json",
        &MockClient::new(ElicitationAcceptAction::new()),
        "sess-1",
    )
    .await
    .unwrap_err();
    assert!(
        invalid.message.starts_with("Invalid elicitation/create request: "),
        "{}",
        invalid.message
    );
    let (headers, payload) = make_wire_request(session_scoped_request("sess-1"));
    let failed = forward_to_client(&headers, &payload, &FailingClient, "sess-1")
        .await
        .unwrap_err();
    assert_eq!(failed.code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn handle_success_publishes_response_to_reply_subject() {
    let nats = MockNatsClient::new();
    let client = MockClient::new(ElicitationAcceptAction::new());
    let request = session_scoped_request("session-001");
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "session-001").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn handle_no_reply_does_not_publish() {
    let nats = MockNatsClient::new();
    let client = MockClient::new(ElicitationAcceptAction::new());
    let request = session_scoped_request("session-001");
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, None, &nats, "session-001").await;

    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn handle_session_id_mismatch_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new(ElicitationAcceptAction::new());
    let request = session_scoped_request("session-other");
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "session-001").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_invalid_payload_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new(ElicitationAcceptAction::new());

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
    let request = session_scoped_request("session-001");
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.err"), &nats, "session-001").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
}

#[tokio::test]
async fn handle_success_flush_failure_exercises_warn_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_flush();
    let client = MockClient::new(ElicitationAcceptAction::new());
    let request = session_scoped_request("session-001");
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "session-001").await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn handle_success_publish_failure_exercises_error_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_publish();
    let client = MockClient::new(ElicitationAcceptAction::new());
    let request = session_scoped_request("session-001");
    let (headers, payload) = make_wire_request(request);

    handle(&headers, &payload, &client, Some("_INBOX.reply"), &nats, "session-001").await;

    assert!(nats.published_messages().is_empty());
}
