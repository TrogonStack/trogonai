use super::*;
use crate::constants::MIN_TIMEOUT_SECS;
use crate::wire;
use async_nats::header::HeaderMap;
use rmcp::model::{
    ClientJsonRpcMessage, ClientNotification, ClientRequest, ConstString, CustomNotification, CustomRequest, ErrorData,
    ListToolsRequest, PaginatedRequestParams, PingRequest, RequestMetaObject, ServerJsonRpcMessage, ServerNotification,
    ServerResult,
};
use rmcp::service::{RoleClient, RoleServer, TxJsonRpcMessage};
use rmcp::transport::common::http_header::{HEADER_MCP_METHOD, HEADER_MCP_PROTOCOL_VERSION};
use std::collections::HashSet;
use trogon_nats::AdvancedMockNatsClient;
use trogon_nats::mocks::MockError;

use crate::McpTransportHeaders;
use crate::nats::subjects::{METHOD_TABLE, method_from_suffix, method_suffix};

mod inbound_route_tests;
mod principal_tests;

fn wire_payload_client(item: &TxJsonRpcMessage<RoleClient>) -> (HeaderMap, Vec<u8>) {
    let encoded = wire::encode_tx::<RoleClient>(item).expect("wire encode");
    (encoded.headers, encoded.body.to_vec())
}

fn wire_payload_server(item: &TxJsonRpcMessage<RoleServer>) -> (HeaderMap, Vec<u8>) {
    let encoded = wire::encode_tx::<RoleServer>(item).expect("wire encode");
    (encoded.headers, encoded.body.to_vec())
}

fn set_wire_response_server(nats: &AdvancedMockNatsClient, subject: &str, item: &TxJsonRpcMessage<RoleServer>) {
    let (headers, payload) = wire_payload_server(item);
    nats.set_response_wire(subject, headers, payload.into());
}

fn message_wire_client(subject: &str, item: &TxJsonRpcMessage<RoleClient>) -> Message {
    let (headers, payload) = wire_payload_client(item);
    Message {
        subject: subject.to_string().into(),
        reply: None,
        payload: payload.into(),
        headers: Some(headers),
        length: 0,
        status: None,
        description: None,
    }
}

fn message_with_reply_wire_client(subject: &str, reply: &str, item: &TxJsonRpcMessage<RoleClient>) -> Message {
    let (headers, payload) = wire_payload_client(item);
    Message {
        subject: subject.to_string().into(),
        reply: Some(reply.to_string().into()),
        payload: payload.into(),
        headers: Some(headers),
        length: 0,
        status: None,
        description: None,
    }
}

fn config() -> Config {
    config_with_prefix("mcp")
}

fn config_with_prefix(prefix: &str) -> Config {
    Config::new(
        McpPrefix::new(prefix).unwrap(),
        trogon_nats::NatsConfig::new(vec!["localhost:4222".to_string()], trogon_nats::NatsAuth::None),
    )
}

fn timeout_config() -> Config {
    config().with_operation_timeout(Duration::from_secs(MIN_TIMEOUT_SECS))
}

fn message(subject: &str, payload: Vec<u8>) -> Message {
    Message {
        subject: subject.to_string().into(),
        reply: None,
        payload: payload.into(),
        headers: Some(HeaderMap::new()),
        length: 0,
        status: None,
        description: None,
    }
}

fn list_tools_request(id: i64) -> ClientJsonRpcMessage {
    let request = ClientRequest::ListToolsRequest(ListToolsRequest {
        method: Default::default(),
        params: Some(PaginatedRequestParams::default()),
        extensions: Default::default(),
    });
    ClientJsonRpcMessage::request(request, RequestId::Number(id))
}

fn mcp_transport_headers(method: &str) -> McpTransportHeaders {
    let mut headers = http::HeaderMap::new();
    headers.insert(HEADER_MCP_PROTOCOL_VERSION, "2026-07-28".parse().unwrap());
    headers.insert(HEADER_MCP_METHOD, method.parse().unwrap());
    headers.insert("Mcp-Param-Region", "us-west1".parse().unwrap());
    McpTransportHeaders::from_http(&headers)
}

fn list_tools_request_with_transport_headers(id: i64) -> ClientJsonRpcMessage {
    let mut request = ListToolsRequest {
        method: Default::default(),
        params: Some(PaginatedRequestParams::default()),
        extensions: Default::default(),
    };
    request.extensions.insert(mcp_transport_headers("tools/list"));
    request.extensions.insert(
        serde_json::from_value::<RequestMetaObject>(serde_json::json!({
            "traceparent": "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
        }))
        .unwrap(),
    );
    ClientJsonRpcMessage::request(ClientRequest::ListToolsRequest(request), RequestId::Number(id))
}

#[tokio::test]
async fn client_transport_sends_requests_to_server_method_subject() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let response = ServerJsonRpcMessage::response(ServerResult::empty(()), RequestId::Number(7));
    set_wire_response_server(&nats, "mcp.v1.server.filesystem.tools.list", &response);
    let mut transport: NatsTransport<RoleClient, AdvancedMockNatsClient> = NatsTransport::for_client(
        nats.clone(),
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();

    transport
        .send(list_tools_request_with_transport_headers(7))
        .await
        .unwrap();

    assert!(matches!(
        transport.receive().await.unwrap(),
        ServerJsonRpcMessage::Response(_)
    ));
    let headers = &nats.requested_headers()[0];
    assert_eq!(
        headers.get(HEADER_MCP_PROTOCOL_VERSION).map(|value| value.as_str()),
        Some("2026-07-28")
    );
    assert_eq!(
        headers.get(HEADER_MCP_METHOD).map(|value| value.as_str()),
        Some("tools/list")
    );
    assert_eq!(
        headers.get("Mcp-Param-region").map(|value| value.as_str()),
        Some("us-west1")
    );
    assert_eq!(
        headers.get(jsonrpc_nats::HEADER_ID).map(|value| value.as_str()),
        Some("7")
    );
    assert!(headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_none());
    let body: serde_json::Value = serde_json::from_slice(&nats.requested_payloads()[0]).unwrap();
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], 7);
    assert_eq!(body["method"], "tools/list");
    assert_eq!(
        body["params"]["_meta"]["traceparent"],
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
    );
}

#[tokio::test]
async fn client_transport_publishes_notifications_to_server_method_subject() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleClient, AdvancedMockNatsClient> = NatsTransport::for_client(
        nats.clone(),
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();

    let mut initialized = rmcp::model::InitializedNotification::default();
    initialized
        .extensions
        .insert(mcp_transport_headers("notifications/initialized"));
    let notification = ClientJsonRpcMessage::notification(ClientNotification::InitializedNotification(initialized));
    transport.send(notification).await.unwrap();

    assert_eq!(
        nats.published_messages(),
        vec!["mcp.v1.server.filesystem.notifications.initialized"]
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&nats.published_payloads()[0]).unwrap(),
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })
    );
    let headers = &nats.published_headers()[0];
    assert_eq!(
        headers.get(HEADER_MCP_PROTOCOL_VERSION).map(|value| value.as_str()),
        Some("2026-07-28")
    );
    assert_eq!(
        headers.get(HEADER_MCP_METHOD).map(|value| value.as_str()),
        Some("notifications/initialized")
    );
    assert_eq!(
        headers.get("Mcp-Param-region").map(|value| value.as_str()),
        Some("us-west1")
    );
    assert!(headers.get(jsonrpc_nats::HEADER_ID).is_none());
    assert!(headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_none());
}

#[test]
fn mcp_wire_uses_complete_canonical_bodies_with_derived_jsonrpc_headers() {
    let request = list_tools_request(7);
    let request_wire = wire::encode_tx::<RoleClient>(&request).unwrap();
    let request_body: serde_json::Value = serde_json::from_slice(&request_wire.body).unwrap();
    assert_eq!(request_body["jsonrpc"], "2.0");
    assert_eq!(request_body["id"], 7);
    assert_eq!(request_body["method"], "tools/list");
    assert!(request_body["params"].is_object());
    assert_eq!(
        request_wire
            .headers
            .get(jsonrpc_nats::HEADER_ID)
            .map(|value| value.as_str()),
        Some("7")
    );
    assert!(request_wire.headers.get(jsonrpc_nats::HEADER_ERROR_CODE).is_none());

    let success = ServerJsonRpcMessage::response(ServerResult::empty(()), RequestId::Number(7));
    let success_wire = wire::encode_tx::<RoleServer>(&success).unwrap();
    let success_body: serde_json::Value = serde_json::from_slice(&success_wire.body).unwrap();
    assert_eq!(success_body["jsonrpc"], "2.0");
    assert_eq!(success_body["id"], 7);
    assert!(success_body.get("result").is_some());
    assert_eq!(
        success_wire
            .headers
            .get(jsonrpc_nats::HEADER_ID)
            .map(|value| value.as_str()),
        Some("7")
    );

    let error = ServerJsonRpcMessage::error(
        ErrorData::internal_error("request failed", None),
        Some(RequestId::Number(7)),
    );
    let error_wire = wire::encode_tx::<RoleServer>(&error).unwrap();
    let error_body: serde_json::Value = serde_json::from_slice(&error_wire.body).unwrap();
    assert_eq!(error_body["jsonrpc"], "2.0");
    assert_eq!(error_body["id"], 7);
    assert_eq!(error_body["error"]["code"], -32603);
    assert_eq!(
        error_wire
            .headers
            .get(jsonrpc_nats::HEADER_ID)
            .map(|value| value.as_str()),
        Some("7")
    );
    assert_eq!(
        error_wire
            .headers
            .get(jsonrpc_nats::HEADER_ERROR_CODE)
            .map(|value| value.as_str()),
        Some("-32603")
    );
}

#[test]
fn mcp_wire_rejects_subject_method_mismatch() {
    let request = list_tools_request(7);
    let encoded = wire::encode_tx::<RoleClient>(&request).unwrap();

    assert!(matches!(
        wire::decode_rx::<RoleServer>(
            Direction::Request,
            Some("resources/list"),
            &encoded.headers,
            &encoded.body,
        ),
        Err(NatsTransportError::Codec(
            jsonrpc_nats::CodecError::MethodProjectionMismatch { projected, actual }
        )) if projected == "resources/list" && actual == "tools/list"
    ));
}

#[tokio::test]
async fn server_transport_receives_client_request_from_subscription() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleServer, AdvancedMockNatsClient> = NatsTransport::for_server(
        nats,
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();
    let request =
        ClientJsonRpcMessage::request(ClientRequest::PingRequest(PingRequest::default()), RequestId::Number(9));

    inbound
        .unbounded_send(message_wire_client("mcp.v1.server.filesystem.ping", &request))
        .unwrap();

    assert!(matches!(
        transport.receive().await.unwrap(),
        ClientJsonRpcMessage::Request(_)
    ));
}

#[tokio::test]
async fn server_transport_publishes_response_to_remembered_reply_subject() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleServer, AdvancedMockNatsClient> = NatsTransport::for_server(
        nats.clone(),
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();
    let request =
        ClientJsonRpcMessage::request(ClientRequest::PingRequest(PingRequest::default()), RequestId::Number(9));

    inbound
        .unbounded_send(message_with_reply_wire_client(
            "mcp.v1.server.filesystem.ping",
            "_INBOX.desktop.1",
            &request,
        ))
        .unwrap();

    assert!(matches!(
        transport.receive().await.unwrap(),
        ClientJsonRpcMessage::Request(_)
    ));
    transport
        .send(ServerJsonRpcMessage::response(
            ServerResult::empty(()),
            RequestId::Number(9),
        ))
        .await
        .unwrap();

    assert_eq!(nats.published_messages(), vec!["_INBOX.desktop.1"]);
}

#[tokio::test]
async fn server_transport_keeps_reply_subject_until_response_publish_succeeds() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleServer, AdvancedMockNatsClient> = NatsTransport::for_server(
        nats.clone(),
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();
    let request = ClientJsonRpcMessage::request(
        ClientRequest::PingRequest(PingRequest::default()),
        RequestId::Number(19),
    );

    inbound
        .unbounded_send(message_with_reply_wire_client(
            "mcp.v1.server.filesystem.ping",
            "_INBOX.desktop.retry",
            &request,
        ))
        .unwrap();

    assert!(matches!(
        transport.receive().await.unwrap(),
        ClientJsonRpcMessage::Request(_)
    ));
    let response = ServerJsonRpcMessage::response(ServerResult::empty(()), RequestId::Number(19));
    nats.fail_next_publish();

    let failed = transport.send(response.clone()).await;
    assert!(matches!(failed, Err(NatsTransportError::Publish { .. })));

    transport.send(response.clone()).await.unwrap();
    assert_eq!(nats.published_messages(), vec!["_INBOX.desktop.retry"]);

    let duplicate = transport.send(response).await;
    assert!(matches!(duplicate, Err(NatsTransportError::MissingReplySubject)));
}

#[tokio::test]
async fn server_transport_publishes_error_to_remembered_reply_subject() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleServer, AdvancedMockNatsClient> = NatsTransport::for_server(
        nats.clone(),
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();
    let request =
        ClientJsonRpcMessage::request(ClientRequest::PingRequest(PingRequest::default()), RequestId::Number(9));

    inbound
        .unbounded_send(message_with_reply_wire_client(
            "mcp.v1.server.filesystem.ping",
            "_INBOX.desktop.2",
            &request,
        ))
        .unwrap();

    assert!(matches!(
        transport.receive().await.unwrap(),
        ClientJsonRpcMessage::Request(_)
    ));
    transport
        .send(ServerJsonRpcMessage::error(
            ErrorData::internal_error("request failed", None),
            Some(RequestId::Number(9)),
        ))
        .await
        .unwrap();

    assert_eq!(nats.published_messages(), vec!["_INBOX.desktop.2"]);
}

#[tokio::test]
async fn server_transport_publishes_notifications_to_client_method_subject() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleServer, AdvancedMockNatsClient> = NatsTransport::for_server(
        nats.clone(),
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();

    let notification =
        ServerJsonRpcMessage::notification(ServerNotification::ToolListChangedNotification(Default::default()));
    transport.send(notification).await.unwrap();

    assert_eq!(
        nats.published_messages(),
        vec!["mcp.v1.client.desktop.notifications.tools.list_changed"]
    );
}

#[tokio::test]
async fn server_transport_rejects_response_without_reply_subject() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleServer, AdvancedMockNatsClient> = NatsTransport::for_server(
        nats,
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();

    let result = transport
        .send(ServerJsonRpcMessage::response(
            ServerResult::empty(()),
            RequestId::Number(9),
        ))
        .await;

    assert!(matches!(result, Err(NatsTransportError::MissingReplySubject)));
}

#[tokio::test]
async fn server_transport_receives_client_notification_without_reply_subject() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleServer, AdvancedMockNatsClient> = NatsTransport::for_server(
        nats,
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();
    let notification = ClientJsonRpcMessage::notification(rmcp::model::ClientNotification::InitializedNotification(
        Default::default(),
    ));

    inbound
        .unbounded_send(message_wire_client(
            "mcp.v1.server.filesystem.notifications.initialized",
            &notification,
        ))
        .unwrap();

    assert!(matches!(
        transport.receive().await.unwrap(),
        ClientJsonRpcMessage::Notification(_)
    ));
}

#[tokio::test]
async fn transport_close_is_a_noop() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleClient, AdvancedMockNatsClient> = NatsTransport::for_client(
        nats,
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();

    transport.close().await.unwrap();
}

#[tokio::test]
async fn transport_skips_invalid_subscription_payloads() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleServer, AdvancedMockNatsClient> = NatsTransport::for_server(
        nats,
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();
    let request = ClientJsonRpcMessage::request(
        ClientRequest::PingRequest(PingRequest::default()),
        RequestId::Number(10),
    );

    inbound
        .unbounded_send(message("mcp.v1.server.filesystem.ping", b"not-json".to_vec()))
        .unwrap();
    inbound
        .unbounded_send(message_wire_client("mcp.v1.server.filesystem.ping", &request))
        .unwrap();

    assert!(matches!(
        transport.receive().await.unwrap(),
        ClientJsonRpcMessage::Request(_)
    ));
}

#[tokio::test]
async fn client_transport_subscribe_failure_is_reported() {
    let nats = AdvancedMockNatsClient::new();

    let result = NatsTransport::<RoleClient, AdvancedMockNatsClient>::for_client(
        nats,
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await;

    assert!(matches!(result, Err(NatsTransportError::Subscribe { .. })));
}

#[tokio::test]
async fn client_transport_request_failure_is_reported() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    nats.fail_next_request();
    let mut transport: NatsTransport<RoleClient, AdvancedMockNatsClient> = NatsTransport::for_client(
        nats,
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();

    let result = transport.send(list_tools_request(11)).await;

    assert!(matches!(result, Err(NatsTransportError::Request { .. })));
}

#[tokio::test(start_paused = true)]
async fn client_transport_request_timeout_is_reported() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    nats.hang_next_request();
    let mut transport: NatsTransport<RoleClient, AdvancedMockNatsClient> = NatsTransport::for_client(
        nats,
        &timeout_config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();

    let result = transport.send(list_tools_request(12)).await;

    assert!(matches!(result, Err(NatsTransportError::RequestTimedOut { .. })));
}

#[tokio::test(start_paused = true)]
async fn client_transport_publish_timeout_is_reported() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    nats.hang_next_publish();
    let mut transport: NatsTransport<RoleClient, AdvancedMockNatsClient> = NatsTransport::for_client(
        nats,
        &timeout_config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();
    let notification = ClientJsonRpcMessage::notification(rmcp::model::ClientNotification::InitializedNotification(
        Default::default(),
    ));

    let result = transport.send(notification).await;

    assert!(matches!(result, Err(NatsTransportError::PublishTimedOut { .. })));
}

#[tokio::test]
async fn client_transport_publish_failure_is_reported() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    nats.fail_next_publish();
    let mut transport: NatsTransport<RoleClient, AdvancedMockNatsClient> = NatsTransport::for_client(
        nats,
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();
    let notification = ClientJsonRpcMessage::notification(rmcp::model::ClientNotification::InitializedNotification(
        Default::default(),
    ));

    let result = transport.send(notification).await;

    assert!(matches!(result, Err(NatsTransportError::Publish { .. })));
}

#[tokio::test]
async fn client_transport_flush_failure_is_reported() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    nats.fail_next_flush();
    let mut transport: NatsTransport<RoleClient, AdvancedMockNatsClient> = NatsTransport::for_client(
        nats,
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();
    let notification = ClientJsonRpcMessage::notification(rmcp::model::ClientNotification::InitializedNotification(
        Default::default(),
    ));

    let result = transport.send(notification).await;

    assert!(matches!(result, Err(NatsTransportError::Flush { .. })));
}

#[test]
fn custom_method_suffix_round_trips_without_collisions() {
    let slash_method = "example/custom.method";
    let dot_method = "example.custom/method";
    let slash_suffix = method_suffix(slash_method).unwrap();
    let dot_suffix = method_suffix(dot_method).unwrap();

    assert!(slash_suffix.starts_with("custom."));
    assert!(dot_suffix.starts_with("custom."));
    assert_ne!(slash_suffix, dot_suffix);
    assert_eq!(method_from_suffix(&slash_suffix).unwrap(), slash_method);
    assert_eq!(method_from_suffix(&dot_suffix).unwrap(), dot_method);
    assert_eq!(method_from_suffix(&method_suffix("").unwrap()).unwrap(), "");
}

#[test]
fn unknown_suffix_without_the_custom_escape_has_no_method() {
    // A subject terminal that is neither a table suffix nor the escape names no
    // method at all, so the inverse mapping refuses rather than inventing one.
    let err = method_from_suffix("not.a.known.terminal").expect_err("no method");
    assert!(matches!(
        err,
        crate::nats::subjects::methods::MethodMapError::UnsupportedMethod { ref method } if method == "not.a.known.terminal"
    ));
}

#[test]
fn custom_suffix_that_is_not_base64url_is_rejected() {
    let err = method_from_suffix("custom.!!not-base64!!").expect_err("undecodable");
    assert!(matches!(
        err,
        crate::nats::subjects::methods::MethodMapError::InvalidCustomMethodSuffix { .. }
    ));
}

#[test]
fn custom_suffix_that_decodes_to_invalid_utf8_is_rejected() {
    // `_w` is valid base64url for the byte 0xFF, which is not valid UTF-8.
    let err = method_from_suffix("custom._w").expect_err("not utf-8");
    assert!(matches!(
        err,
        crate::nats::subjects::methods::MethodMapError::InvalidCustomMethodSuffix { .. }
    ));
}

#[tokio::test]
async fn client_transport_routes_custom_notification_with_canonical_method() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleClient, AdvancedMockNatsClient> = NatsTransport::for_client(
        nats.clone(),
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();
    let method = "example/future.notification";
    let notification = ClientJsonRpcMessage::notification(ClientNotification::CustomNotification(
        CustomNotification::new(method, Some(serde_json::json!({"enabled": true}))),
    ));

    transport.send(notification).await.unwrap();

    let expected_suffix = method_suffix(method).unwrap();
    assert_eq!(
        nats.published_messages(),
        vec![format!("mcp.v1.server.filesystem.{expected_suffix}")]
    );
    let body: serde_json::Value = serde_json::from_slice(&nats.published_payloads()[0]).unwrap();
    assert_eq!(body["method"], method);
    assert_eq!(body["params"], serde_json::json!({"enabled": true}));
}

#[tokio::test]
async fn server_transport_receives_custom_request_from_encoded_subject() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport: NatsTransport<RoleServer, AdvancedMockNatsClient> = NatsTransport::for_server(
        nats,
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();
    let method = "example/future.request";
    let request = ClientJsonRpcMessage::request(
        ClientRequest::CustomRequest(CustomRequest::new(method, Some(serde_json::json!({"cursor": "next"})))),
        RequestId::Number(23),
    );
    let suffix = method_suffix(method).unwrap();

    inbound
        .unbounded_send(message_wire_client(
            &format!("mcp.v1.server.filesystem.{suffix}"),
            &request,
        ))
        .unwrap();

    let ClientJsonRpcMessage::Request(received) = transport.receive().await.unwrap() else {
        panic!("expected custom request");
    };
    let ClientRequest::CustomRequest(custom) = received.request else {
        panic!("expected custom request variant");
    };
    assert_eq!(custom.method, method);
    assert_eq!(custom.params, Some(serde_json::json!({"cursor": "next"})));
}

#[test]
fn method_suffix_maps_rmcp_methods_to_acp_style_subject_suffixes() {
    assert_eq!(method_suffix("tools/list").unwrap(), "tools.list");
    assert_eq!(
        method_suffix("sampling/createMessage").unwrap(),
        "sampling.create_message"
    );
    assert_eq!(
        method_suffix("notifications/tools/list_changed").unwrap(),
        "notifications.tools.list_changed"
    );
}

#[test]
fn method_table_round_trips_with_no_duplicates() {
    let methods: HashSet<&str> = METHOD_TABLE.iter().map(|(method, _)| *method).collect();
    let suffixes: HashSet<&str> = METHOD_TABLE.iter().map(|(_, suffix)| *suffix).collect();
    assert_eq!(methods.len(), METHOD_TABLE.len(), "duplicate method in METHOD_TABLE");
    assert_eq!(suffixes.len(), METHOD_TABLE.len(), "duplicate suffix in METHOD_TABLE");

    for (method, suffix) in METHOD_TABLE {
        assert_eq!(method_suffix(method).unwrap(), *suffix);
        assert_eq!(method_from_suffix(suffix).unwrap(), *method);
    }
}

#[test]
fn method_table_covers_every_rmcp_routable_method() {
    fn table_contains(method: &str) -> bool {
        METHOD_TABLE.iter().any(|(m, _)| *m == method)
    }

    // Standard ClientRequest methods use stable readable suffixes. CustomRequest
    // methods use the reversible fallback covered above.
    assert!(table_contains(rmcp::model::PingRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::InitializeResultMethod::VALUE));
    assert!(table_contains(rmcp::model::DiscoverRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::CompleteRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::SetLevelRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::GetPromptRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::ListPromptsRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::ListResourcesRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::ListResourceTemplatesRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::ReadResourceRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::SubscriptionsListenRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::SubscribeRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::UnsubscribeRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::CallToolRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::ListToolsRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::GetTaskMethod::VALUE));
    assert!(table_contains(rmcp::model::UpdateTaskMethod::VALUE));
    assert!(table_contains(rmcp::model::CancelTaskMethod::VALUE));

    // Standard ClientNotification methods use stable readable suffixes.
    assert!(table_contains(rmcp::model::CancelledNotificationMethod::VALUE));
    assert!(table_contains(rmcp::model::ProgressNotificationMethod::VALUE));
    assert!(table_contains(rmcp::model::InitializedNotificationMethod::VALUE));
    assert!(table_contains(rmcp::model::RootsListChangedNotificationMethod::VALUE));

    // Standard ServerRequest methods use stable readable suffixes.
    // PingRequestMethod backs both ClientRequest::PingRequest and
    // ServerRequest::PingRequest and was already asserted above.
    assert!(table_contains(rmcp::model::CreateMessageRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::ListRootsRequestMethod::VALUE));
    assert!(table_contains(rmcp::model::ElicitationCreateRequestMethod::VALUE));

    // Standard ServerNotification methods use stable readable suffixes.
    // CancelledNotificationMethod and ProgressNotificationMethod back both
    // ClientNotification and ServerNotification variants and were already
    // asserted above.
    assert!(table_contains(rmcp::model::LoggingMessageNotificationMethod::VALUE));
    assert!(table_contains(rmcp::model::ResourceUpdatedNotificationMethod::VALUE));
    assert!(table_contains(
        rmcp::model::ResourceListChangedNotificationMethod::VALUE
    ));
    assert!(table_contains(rmcp::model::ToolListChangedNotificationMethod::VALUE));
    assert!(table_contains(rmcp::model::PromptListChangedNotificationMethod::VALUE));
    assert!(table_contains(
        rmcp::model::SubscriptionsAcknowledgedNotificationMethod::VALUE
    ));
    assert!(table_contains(rmcp::model::TaskStatusNotificationMethod::VALUE));
}

#[test]
fn transport_error_display_and_source_are_specific() {
    let json_error = || serde_json::from_str::<serde_json::Value>("").unwrap_err();

    let subscribe = NatsTransportError::Subscribe {
        source: Box::new(MockError("nats".to_string())),
    };
    assert_eq!(subscribe.to_string(), "failed to subscribe to MCP NATS subject");
    assert!(std::error::Error::source(&subscribe).is_some());

    let request = NatsTransportError::Request {
        subject: "mcp.v1.server.filesystem.ping".to_string(),
        source: Box::new(MockError("nats".to_string())),
    };
    assert_eq!(
        request.to_string(),
        "failed to request MCP NATS subject mcp.v1.server.filesystem.ping"
    );
    assert!(std::error::Error::source(&request).is_some());

    let timeout = NatsTransportError::RequestTimedOut {
        subject: "mcp.v1.server.filesystem.ping".to_string(),
    };
    assert_eq!(
        timeout.to_string(),
        "timed out requesting MCP NATS subject mcp.v1.server.filesystem.ping"
    );
    assert!(std::error::Error::source(&timeout).is_none());

    let publish = NatsTransportError::Publish {
        subject: "mcp.v1.server.filesystem.notifications.initialized".to_string(),
        source: Box::new(MockError("nats".to_string())),
    };
    assert_eq!(
        publish.to_string(),
        "failed to publish MCP NATS subject mcp.v1.server.filesystem.notifications.initialized"
    );
    assert!(std::error::Error::source(&publish).is_some());

    let publish_timeout = NatsTransportError::PublishTimedOut {
        subject: "mcp.v1.server.filesystem.notifications.initialized".to_string(),
    };
    assert_eq!(
        publish_timeout.to_string(),
        "timed out publishing MCP NATS subject mcp.v1.server.filesystem.notifications.initialized"
    );
    assert!(std::error::Error::source(&publish_timeout).is_none());

    let flush = NatsTransportError::Flush {
        source: Box::new(MockError("nats".to_string())),
    };
    assert_eq!(flush.to_string(), "failed to flush MCP NATS client");
    assert!(std::error::Error::source(&flush).is_some());

    let serialize = NatsTransportError::Serialize(json_error());
    assert_eq!(serialize.to_string(), "failed to serialize MCP JSON-RPC message");
    assert!(std::error::Error::source(&serialize).is_some());

    let deserialize = NatsTransportError::Deserialize(json_error());
    assert_eq!(deserialize.to_string(), "failed to deserialize MCP JSON-RPC message");
    assert!(std::error::Error::source(&deserialize).is_some());

    let missing_method = NatsTransportError::MissingMethod;
    assert_eq!(missing_method.to_string(), "MCP JSON-RPC message is missing a method");
    assert!(std::error::Error::source(&missing_method).is_none());

    let unsupported = NatsTransportError::UnsupportedMethod {
        method: "custom/unknown".to_string(),
    };
    assert_eq!(
        unsupported.to_string(),
        "unsupported MCP method for NATS routing: custom/unknown"
    );
    assert!(std::error::Error::source(&unsupported).is_none());

    let missing_reply = NatsTransportError::MissingReplySubject;
    assert_eq!(missing_reply.to_string(), "missing reply subject for MCP response");
    assert!(std::error::Error::source(&missing_reply).is_none());

    let inbound_closed = NatsTransportError::InboundClosed;
    assert_eq!(inbound_closed.to_string(), "MCP NATS inbound queue is closed");
    assert!(std::error::Error::source(&inbound_closed).is_none());
}
