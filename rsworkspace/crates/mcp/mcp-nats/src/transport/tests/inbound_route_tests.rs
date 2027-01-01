use super::*;

#[tokio::test]
async fn server_matches_the_subscribed_peer_before_decoding_custom_methods() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let config = config_with_prefix("org.server.mcp");
    let mut transport = NatsTransport::for_server(
        nats,
        &config,
        McpPeerId::new("server").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();
    let method = "example/future.request";
    let request = ClientJsonRpcMessage::request(
        ClientRequest::CustomRequest(CustomRequest::new(method, None)),
        RequestId::Number(23),
    );
    let suffix = method_suffix(method).unwrap();
    inbound
        .unbounded_send(message_wire_client(
            &format!("org.server.mcp.v1.server.server.{suffix}"),
            &request,
        ))
        .unwrap();
    drop(inbound);

    assert!(matches!(
        transport.receive().await,
        Some(ClientJsonRpcMessage::Request(received))
            if matches!(&received.request, ClientRequest::CustomRequest(custom) if custom.method == method)
    ));
}

#[tokio::test]
async fn client_allows_role_tokens_in_the_prefix_and_peer() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let config = config_with_prefix("org.client.mcp");
    let mut transport = NatsTransport::for_client(
        nats,
        &config,
        McpPeerId::new("client").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();
    let notification =
        ServerJsonRpcMessage::notification(ServerNotification::ToolListChangedNotification(Default::default()));
    let (headers, payload) = wire_payload_server(&notification);
    let mut event = message(
        "org.client.mcp.v1.client.client.notifications.tools.list_changed",
        payload,
    );
    event.headers = Some(headers);
    inbound.unbounded_send(event).unwrap();
    drop(inbound);

    assert!(matches!(
        transport.receive().await,
        Some(ServerJsonRpcMessage::Notification(_))
    ));
}

#[tokio::test]
async fn rejects_mismatched_prefix_version_role_and_peer() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport = NatsTransport::for_server(
        nats,
        &config(),
        McpPeerId::new("files").unwrap(),
        McpPeerId::new("desktop").unwrap(),
    )
    .await
    .unwrap();
    for subject in [
        "other.v1.server.files.tools.list",
        "mcp.v2.server.files.tools.list",
        "mcp.v1.client.files.tools.list",
        "mcp.v1.server.filesystem.tools.list",
        "mcp.v1.server.files.server.other.tools.list",
    ] {
        inbound
            .unbounded_send(message_wire_client(subject, &list_tools_request(1)))
            .unwrap();
    }
    drop(inbound);

    assert!(transport.receive().await.is_none());
}
