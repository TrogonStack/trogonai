use crate::client::test_support::{RejectingClient, answer_of};
use crate::client::{Incoming, serve};
use crate::client_handler::ClientHandler;
use crate::ext_method_name::ExtMethodName;
use crate::nats::{ClientMethod, FlushClient, PublishClient};
use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::ExtNotification;
use agent_client_protocol::v1::schema::{
    ExtRequest, ExtResponse, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SessionNotification,
};
use async_nats::header::HeaderMap;
use async_trait::async_trait;
use jsonrpc_nats::RequestId;
use serde_json::value::RawValue;
use std::sync::{Arc, Mutex};
use trogon_nats::{AdvancedMockNatsClient, MockNatsClient};

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

async fn handle<N: PublishClient + FlushClient, C: ClientHandler + Sync>(
    headers: &HeaderMap,
    payload: &[u8],
    client: &C,
    reply: Option<&str>,
    nats: &N,
    name: &ExtMethodName,
) {
    let method = ClientMethod::Ext(name.clone());
    serve(
        nats,
        client,
        &method,
        &Incoming {
            session_id: "sess-1",
            headers,
            payload,
            reply,
        },
        TIMEOUT,
    )
    .await;
}

async fn forward_request<C: ClientHandler + Sync>(
    headers: &HeaderMap,
    payload: &[u8],
    client: &C,
    name: &ExtMethodName,
) -> agent_client_protocol::Result<serde_json::Value> {
    answer_of(
        ClientMethod::Ext(name.clone()),
        headers,
        payload,
        client,
        "sess-1",
        TIMEOUT,
    )
    .await
}

struct MockClient {
    notifications: Mutex<Vec<String>>,
}

impl MockClient {
    fn new() -> Self {
        Self {
            notifications: Mutex::new(Vec::new()),
        }
    }

    fn notification_count(&self) -> usize {
        self.notifications.lock().unwrap().len()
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
        Ok(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled))
    }

    async fn ext_method(&self, _: ExtRequest) -> agent_client_protocol::Result<ExtResponse> {
        let raw = RawValue::from_string(r#"{"status":"ok"}"#.to_string()).unwrap();
        Ok(ExtResponse::new(raw.into()))
    }

    async fn ext_notification(&self, args: ExtNotification) -> agent_client_protocol::Result<()> {
        self.notifications.lock().unwrap().push(args.method.to_string());
        Ok(())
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
        Ok(RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled))
    }

    async fn ext_method(&self, _: ExtRequest) -> agent_client_protocol::Result<ExtResponse> {
        Err(agent_client_protocol::Error::new(
            ErrorCode::INTERNAL_ERROR,
            "ext method failed",
        ))
    }

    async fn ext_notification(&self, _: ExtNotification) -> agent_client_protocol::Result<()> {
        Err(agent_client_protocol::Error::new(-1, "notification failed"))
    }
}

fn name(method: &str) -> ExtMethodName {
    ExtMethodName::new(method).unwrap()
}

fn empty_headers() -> HeaderMap {
    HeaderMap::new()
}

fn make_ext_wire_request(method: &str, params_json: &str) -> (HeaderMap, Vec<u8>) {
    let raw = RawValue::from_string(params_json.to_string()).unwrap();
    crate::client::test_support::encode_wire_request(
        name(method).protocol_method(),
        RequestId::Number(1),
        &Arc::<RawValue>::from(raw),
    )
}

fn make_ext_wire_notification(method: &str, params_json: &str) -> (HeaderMap, Vec<u8>) {
    let value: serde_json::Value = serde_json::from_str(params_json).unwrap();
    crate::client::test_support::encode_wire_notification(name(method).protocol_method(), &value)
}

// --- request/response tests ---

#[tokio::test]
async fn request_publishes_response_to_reply_subject() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let (headers, payload) = make_ext_wire_request("my_method", r#"{"key":"value"}"#);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.reply"),
        &nats,
        &name("my_method"),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
    let payloads = nats.published_payloads();
    let parsed: serde_json::Value = serde_json::from_slice(payloads[0].as_ref()).unwrap();
    assert!(parsed["result"].get("status").is_some());
}

#[tokio::test]
async fn request_invalid_payload_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();

    handle(
        &empty_headers(),
        b"not json",
        &client,
        Some("_INBOX.err"),
        &nats,
        &name("my_method"),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    let headers = nats.published_headers()[0].clone();
    assert_eq!(headers.get(jsonrpc_nats::HEADER_ERROR_CODE).unwrap().as_str(), "-32700");
}

#[tokio::test]
async fn request_client_error_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = FailingClient;
    let (headers, payload) = make_ext_wire_request("my_method", r#"{}"#);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.err"),
        &nats,
        &name("my_method"),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    let published_headers = nats.published_headers()[0].clone();
    assert!(published_headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_some());
    let payloads = nats.published_payloads();
    let body: serde_json::Value = serde_json::from_slice(payloads[0].as_ref()).unwrap();
    assert_eq!(body["error"]["message"], "ext method failed");
}

#[tokio::test]
async fn request_publish_failure_exercises_error_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_publish();
    let client = MockClient::new();
    let (headers, payload) = make_ext_wire_request("my_method", r#"{}"#);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.reply"),
        &nats,
        &name("my_method"),
    )
    .await;

    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn request_flush_failure_exercises_warn_path() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_flush();
    let client = MockClient::new();
    let (headers, payload) = make_ext_wire_request("my_method", r#"{}"#);

    handle(
        &headers,
        &payload,
        &client,
        Some("_INBOX.reply"),
        &nats,
        &name("my_method"),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.reply"]);
}

#[tokio::test]
async fn request_missing_params_publishes_error_reply() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();

    handle(
        &empty_headers(),
        b"{}",
        &client,
        Some("_INBOX.err"),
        &nats,
        &name("my_method"),
    )
    .await;

    assert_eq!(nats.published_messages(), vec!["_INBOX.err"]);
    let headers = nats.published_headers()[0].clone();
    assert_eq!(headers.get(jsonrpc_nats::HEADER_ERROR_CODE).unwrap().as_str(), "-32700");
}

// --- notification tests ---

#[tokio::test]
async fn notification_forwards_to_client() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();
    let (headers, payload) = make_ext_wire_notification("my_notify", r#"{"event":"ping"}"#);

    handle(&headers, &payload, &client, None, &nats, &name("my_notify")).await;

    assert_eq!(client.notification_count(), 1);
    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn notification_invalid_payload_does_not_panic() {
    let nats = MockNatsClient::new();
    let client = MockClient::new();

    handle(&empty_headers(), b"not json", &client, None, &nats, &name("my_notify")).await;

    assert_eq!(client.notification_count(), 0);
}

#[tokio::test]
async fn notification_client_error_does_not_panic() {
    let nats = MockNatsClient::new();
    let client = FailingClient;
    let (headers, payload) = make_ext_wire_notification("my_notify", r#"{"event":"ping"}"#);

    handle(&headers, &payload, &client, None, &nats, &name("my_notify")).await;
}

// --- error type tests ---

#[tokio::test]
async fn error_code_and_message_malformed_json() {
    let error = forward_request(&empty_headers(), b"not json", &MockClient::new(), &name("my_method"))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::PARSE_ERROR);
    assert!(error.message.contains("Malformed ext request JSON"));
}

#[tokio::test]
async fn error_code_and_message_client_error() {
    let (headers, payload) = make_ext_wire_request("my_method", "{}");
    let client = RejectingClient::new(ErrorCode::INVALID_PARAMS, "bad request");
    let error = forward_request(&headers, &payload, &client, &name("my_method"))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "bad request");
}

#[tokio::test]
async fn ext_error_reply_text() {
    let malformed = forward_request(&empty_headers(), b"bad", &MockClient::new(), &name("my_method"))
        .await
        .unwrap_err();
    assert!(
        malformed.message.starts_with("Malformed ext request JSON: "),
        "{}",
        malformed.message
    );
    let (headers, payload) = make_ext_wire_request("my_method", "{}");
    let failed = forward_request(&headers, &payload, &FailingClient, &name("my_method"))
        .await
        .unwrap_err();
    assert_eq!(failed.message, "ext method failed");
}

#[tokio::test]
async fn ext_error_reply_code() {
    let malformed = forward_request(&empty_headers(), b"bad", &MockClient::new(), &name("my_method"))
        .await
        .unwrap_err();
    assert!(malformed.data.is_none());
    let (headers, payload) = make_ext_wire_request("my_method", "{}");
    let failed = forward_request(&headers, &payload, &FailingClient, &name("my_method"))
        .await
        .unwrap_err();
    assert_eq!(failed.code, ErrorCode::INTERNAL_ERROR);
}

#[tokio::test]
async fn forward_request_invalid_payload_returns_error() {
    let client = MockClient::new();

    let result = forward_request(&empty_headers(), b"{}", &client, &name("my_method")).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().code, ErrorCode::PARSE_ERROR);
}
