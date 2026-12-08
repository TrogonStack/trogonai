use crate::client_handler::ClientHandler;
use agent_client_protocol::v1::schema::CompleteElicitationNotification;
use agent_client_protocol::v1::schema::{
    CreateElicitationRequest, CreateElicitationResponse, ElicitationAcceptAction, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse,
};
use async_nats::header::HeaderMap;
use async_trait::async_trait;
use std::sync::Mutex;

struct MockClient {
    completions_received: Mutex<Vec<String>>,
    should_fail: bool,
}

impl MockClient {
    fn new() -> Self {
        Self {
            completions_received: Mutex::new(Vec::new()),
            should_fail: false,
        }
    }

    fn failing() -> Self {
        Self {
            completions_received: Mutex::new(Vec::new()),
            should_fail: true,
        }
    }

    fn completion_count(&self) -> usize {
        self.completions_received.lock().unwrap().len()
    }
}

#[async_trait]
impl ClientHandler for MockClient {
    async fn session_notification(
        &self,
        _: agent_client_protocol::v1::schema::SessionNotification,
    ) -> agent_client_protocol::Result<()> {
        Ok(())
    }

    async fn request_permission(
        &self,
        _: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        Ok(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled))
    }

    async fn elicitation_complete(
        &self,
        notification: CompleteElicitationNotification,
    ) -> agent_client_protocol::Result<()> {
        if self.should_fail {
            return Err(agent_client_protocol::Error::new(-1, "mock failure"));
        }
        self.completions_received
            .lock()
            .unwrap()
            .push(format!("{:?}", notification));
        Ok(())
    }
}

fn empty_headers() -> HeaderMap {
    HeaderMap::new()
}

fn test_metrics() -> crate::metrics::Metrics {
    crate::metrics::Metrics::new(&opentelemetry::global::meter("elicitation-complete-test"))
}

#[tokio::test]
async fn forwards_notification_to_client() {
    let client = MockClient::new();
    let notification = CompleteElicitationNotification::new("elicitation-1");
    let (headers, payload) =
        crate::client::test_support::encode_wire_notification("elicitation/complete", &notification);

    crate::client::elicitation_complete(&headers, &payload, &client, &test_metrics()).await;

    assert_eq!(client.completion_count(), 1);
}

#[tokio::test]
async fn invalid_payload_does_not_panic() {
    let client = MockClient::new();
    crate::client::elicitation_complete(&empty_headers(), b"not json", &client, &test_metrics()).await;
    assert_eq!(client.completion_count(), 0);
}

#[tokio::test]
async fn client_error_does_not_panic() {
    let client = MockClient::failing();
    let notification = CompleteElicitationNotification::new("elicitation-1");
    let (headers, payload) =
        crate::client::test_support::encode_wire_notification("elicitation/complete", &notification);

    crate::client::elicitation_complete(&headers, &payload, &client, &test_metrics()).await;
}

#[tokio::test]
async fn delivers_each_completion_in_the_order_given() {
    let client = MockClient::new();
    for id in ["elicitation-1", "elicitation-2"] {
        let notification = CompleteElicitationNotification::new(id);
        let (headers, payload) =
            crate::client::test_support::encode_wire_notification("elicitation/complete", &notification);
        crate::client::elicitation_complete(&headers, &payload, &client, &test_metrics()).await;
    }

    let received = client.completions_received.lock().unwrap();
    assert_eq!(received.len(), 2);
    assert!(
        received[0].contains("elicitation-1") && received[1].contains("elicitation-2"),
        "{received:?}"
    );
}

#[tokio::test]
async fn mock_client_trait_coverage() {
    let client = MockClient::new();
    let action = ElicitationAcceptAction::new();
    let mode = agent_client_protocol::v1::schema::ElicitationFormMode::new(
        agent_client_protocol::v1::schema::ElicitationSessionScope::new("sess-1"),
        agent_client_protocol::v1::schema::ElicitationSchema::new(),
    );
    let req = CreateElicitationRequest::new(mode, "please respond");
    let resp = client.elicitation_create(req).await;
    assert!(resp.is_err());
    let _ = CreateElicitationResponse::new(action);
}
