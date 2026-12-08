use crate::client_handler::ClientHandler;
use agent_client_protocol::v1::schema::SessionNotification;
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SessionUpdate, ToolCallUpdate, ToolCallUpdateFields,
};
use async_nats::header::HeaderMap;
use async_trait::async_trait;
use std::sync::Mutex;

struct MockClient {
    notifications_received: Mutex<Vec<String>>,
    should_fail: bool,
}

impl MockClient {
    fn new() -> Self {
        Self {
            notifications_received: Mutex::new(Vec::new()),
            should_fail: false,
        }
    }

    fn failing() -> Self {
        Self {
            notifications_received: Mutex::new(Vec::new()),
            should_fail: true,
        }
    }

    fn notification_count(&self) -> usize {
        self.notifications_received.lock().unwrap().len()
    }
}

#[async_trait]
impl ClientHandler for MockClient {
    async fn session_notification(&self, notification: SessionNotification) -> agent_client_protocol::Result<()> {
        if self.should_fail {
            return Err(agent_client_protocol::Error::new(-1, "mock failure"));
        }
        self.notifications_received
            .lock()
            .unwrap()
            .push(format!("{:?}", notification));
        Ok(())
    }

    async fn request_permission(
        &self,
        _: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        Ok(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled))
    }
}

fn empty_headers() -> HeaderMap {
    HeaderMap::new()
}

fn test_metrics() -> crate::metrics::Metrics {
    crate::metrics::Metrics::new(&opentelemetry::global::meter("session-update-test"))
}

#[tokio::test]
async fn forwards_notification_to_client() {
    let client = MockClient::new();
    let notification = SessionNotification::new(
        "session-001",
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("hello"))),
    );
    let (headers, payload) = crate::client::test_support::encode_wire_notification("session/update", &notification);

    crate::client::session_update(&headers, &payload, &client, &test_metrics()).await;

    assert_eq!(client.notification_count(), 1);
}

#[tokio::test]
async fn invalid_payload_does_not_panic() {
    let client = MockClient::new();
    crate::client::session_update(&empty_headers(), b"not json", &client, &test_metrics()).await;
    assert_eq!(client.notification_count(), 0);
}

#[tokio::test]
async fn client_error_does_not_panic() {
    let client = MockClient::failing();
    let notification = SessionNotification::new(
        "session-001",
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from("hello"))),
    );
    let (headers, payload) = crate::client::test_support::encode_wire_notification("session/update", &notification);

    crate::client::session_update(&headers, &payload, &client, &test_metrics()).await;
}

#[tokio::test]
async fn delivers_each_update_in_the_order_given() {
    let client = MockClient::new();
    for text in ["first", "second"] {
        let notification = SessionNotification::new(
            "session-001",
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(text))),
        );
        let (headers, payload) = crate::client::test_support::encode_wire_notification("session/update", &notification);
        crate::client::session_update(&headers, &payload, &client, &test_metrics()).await;
    }

    let received = client.notifications_received.lock().unwrap();
    assert_eq!(received.len(), 2);
    assert!(
        received[0].contains("first") && received[1].contains("second"),
        "{received:?}"
    );
}

#[tokio::test]
async fn mock_client_trait_coverage() {
    let client = MockClient::new();
    let tool_call = ToolCallUpdate::new("call-1", ToolCallUpdateFields::new());
    let req = RequestPermissionRequest::new("sess-1", tool_call, vec![]);
    assert!(client.request_permission(req).await.is_ok());
}
