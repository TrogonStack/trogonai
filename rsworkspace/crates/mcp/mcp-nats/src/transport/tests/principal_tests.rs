use super::*;
use crate::nats::subjects::McpRole;
use trogon_identity_types::SubjectPrincipal;

fn caller() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "ana").unwrap()
}

fn other_caller() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "bea").unwrap()
}

fn confined_inbox() -> &'static str {
    "_INBOX.person.ana.nuid.1"
}

fn server_principal_scope() -> TransportScope {
    TransportScope::Principal {
        local_role: McpRole::Server,
        local_peer_id: McpPeerId::new("filesystem").unwrap(),
        caller: caller(),
    }
}

#[test]
fn inbound_method_accepts_the_bound_caller_and_rejects_a_foreign_caller() {
    let prefix = McpPrefix::new("mcp").unwrap();
    let inbound_prefix = "mcp.v1.server.filesystem.person.ana.";
    let scope = server_principal_scope();

    assert_eq!(
        inbound_method(
            "mcp.v1.server.filesystem.person.ana.ping",
            &prefix,
            inbound_prefix,
            &scope,
        )
        .unwrap(),
        "ping"
    );
    assert!(matches!(
        inbound_method(
            "mcp.v1.server.filesystem.person.bea.ping",
            &prefix,
            inbound_prefix,
            &scope,
        ),
        Err(NatsTransportError::PrincipalRouteMismatch)
    ));
}

#[tokio::test]
async fn principal_client_subscribes_only_to_its_own_caller_subjects() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let _transport = NatsTransport::for_client_principal(
        nats.clone(),
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
        caller(),
    )
    .await
    .unwrap();

    assert_eq!(nats.subscribed_to(), vec!["mcp.v1.client.desktop.person.ana.>"]);
}

#[tokio::test]
async fn principal_server_subscribes_only_to_its_own_caller_subjects() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let _transport = NatsTransport::for_server_principal(
        nats.clone(),
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
        caller(),
    )
    .await
    .unwrap();

    assert_eq!(nats.subscribed_to(), vec!["mcp.v1.server.filesystem.person.ana.>"]);
}

#[tokio::test]
async fn principal_client_sends_requests_on_the_bound_caller_subject() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let response = ServerJsonRpcMessage::response(ServerResult::empty(()), RequestId::Number(7));
    set_wire_response_server(&nats, "mcp.v1.server.filesystem.person.ana.tools.list", &response);
    let mut transport = NatsTransport::for_client_principal(
        nats.clone(),
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
        caller(),
    )
    .await
    .unwrap();

    transport.send(list_tools_request(7)).await.unwrap();

    assert!(matches!(
        transport.receive().await.unwrap(),
        ServerJsonRpcMessage::Response(_)
    ));
}

#[tokio::test]
async fn principal_client_publishes_notifications_on_the_bound_caller_subject() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let mut transport = NatsTransport::for_client_principal(
        nats.clone(),
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
        caller(),
    )
    .await
    .unwrap();
    let notification = ClientJsonRpcMessage::notification(rmcp::model::ClientNotification::InitializedNotification(
        Default::default(),
    ));

    transport.send(notification).await.unwrap();

    assert_eq!(
        nats.published_messages(),
        vec!["mcp.v1.server.filesystem.person.ana.notifications.initialized"]
    );
}

#[tokio::test]
async fn principal_client_routes_custom_methods_with_the_canonical_suffix() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let mut transport = NatsTransport::for_client_principal(
        nats.clone(),
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
        caller(),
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
        vec![format!("mcp.v1.server.filesystem.person.ana.{expected_suffix}")]
    );
}

#[tokio::test]
async fn principal_server_publishes_callbacks_and_notifications_on_the_bound_caller_subject() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let callback = ServerJsonRpcMessage::request(
        rmcp::model::ServerRequest::PingRequest(PingRequest::default()),
        RequestId::Number(4),
    );
    let response = ClientJsonRpcMessage::response(rmcp::model::ClientResult::empty(()), RequestId::Number(4));
    let (headers, payload) = wire_payload_client(&response);
    nats.set_response_wire("mcp.v1.client.desktop.person.ana.ping", headers, payload.into());
    let mut transport = NatsTransport::for_server_principal(
        nats.clone(),
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
        caller(),
    )
    .await
    .unwrap();

    transport.send(callback).await.unwrap();
    assert!(matches!(
        transport.receive().await.unwrap(),
        ClientJsonRpcMessage::Response(_)
    ));

    let notification =
        ServerJsonRpcMessage::notification(ServerNotification::ToolListChangedNotification(Default::default()));
    transport.send(notification).await.unwrap();
    assert_eq!(
        nats.published_messages(),
        vec!["mcp.v1.client.desktop.person.ana.notifications.tools.list_changed"]
    );
}

#[tokio::test]
async fn principal_server_receives_matching_requests_and_replies_on_a_confined_inbox() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport = NatsTransport::for_server_principal(
        nats.clone(),
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
        caller(),
    )
    .await
    .unwrap();
    let request =
        ClientJsonRpcMessage::request(ClientRequest::PingRequest(PingRequest::default()), RequestId::Number(9));

    inbound
        .unbounded_send(message_with_reply_wire_client(
            "mcp.v1.server.filesystem.person.ana.ping",
            confined_inbox(),
            &request,
        ))
        .unwrap();
    drop(inbound);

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

    assert_eq!(nats.published_messages(), vec![confined_inbox()]);
}

#[tokio::test]
async fn principal_client_receives_matching_callbacks_including_custom_methods() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport = NatsTransport::for_client_principal(
        nats,
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
        caller(),
    )
    .await
    .unwrap();
    let method = "example/future.request";
    let request = ServerJsonRpcMessage::request(
        rmcp::model::ServerRequest::CustomRequest(CustomRequest::new(method, None)),
        RequestId::Number(23),
    );
    let suffix = method_suffix(method).unwrap();
    let (headers, payload) = wire_payload_server(&request);
    inbound
        .unbounded_send(Message {
            subject: format!("mcp.v1.client.desktop.person.ana.{suffix}").into(),
            reply: Some(confined_inbox().into()),
            payload: payload.into(),
            headers: Some(headers),
            length: 0,
            status: None,
            description: None,
        })
        .unwrap();
    drop(inbound);

    assert!(matches!(
        transport.receive().await,
        Some(ServerJsonRpcMessage::Request(received))
            if matches!(&received.request, rmcp::model::ServerRequest::CustomRequest(custom) if custom.method == method)
    ));
}

#[tokio::test]
async fn principal_transport_keeps_role_tokens_in_the_prefix_and_peer_from_moving_the_caller() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let config = config_with_prefix("org.server.mcp");
    let caller = SubjectPrincipal::from_tokens("person", "server").unwrap();
    let mut transport = NatsTransport::for_server_principal(
        nats,
        &config,
        McpPeerId::new("server").unwrap(),
        McpPeerId::new("desktop").unwrap(),
        caller,
    )
    .await
    .unwrap();
    let request =
        ClientJsonRpcMessage::request(ClientRequest::PingRequest(PingRequest::default()), RequestId::Number(3));
    inbound
        .unbounded_send(message_with_reply_wire_client(
            "org.server.mcp.v1.server.server.person.server.ping",
            "_INBOX.person.server.nuid.1",
            &request,
        ))
        .unwrap();
    drop(inbound);

    assert!(matches!(
        transport.receive().await,
        Some(ClientJsonRpcMessage::Request(_))
    ));
}

#[tokio::test]
async fn principal_server_rejects_wrong_principal_legacy_and_noncanonical_deliveries_before_recording_a_reply() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport = NatsTransport::for_server_principal(
        nats.clone(),
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
        caller(),
    )
    .await
    .unwrap();
    let rejected = ClientJsonRpcMessage::request(
        ClientRequest::PingRequest(PingRequest::default()),
        RequestId::Number(11),
    );
    for subject in [
        format!("mcp.v1.server.filesystem.{}.ping", other_caller()),
        "mcp.v1.server.filesystem.ping".to_string(),
        "mcp.v1.server.filesystem.person.ana.custom.dG9vbHMvbGlzdA".to_string(),
        "mcp.v1.client.filesystem.person.ana.ping".to_string(),
        "mcp.v1.server.files.person.ana.ping".to_string(),
        "other.v1.server.filesystem.person.ana.ping".to_string(),
    ] {
        inbound
            .unbounded_send(message_with_reply_wire_client(&subject, confined_inbox(), &rejected))
            .unwrap();
    }
    let accepted = ClientJsonRpcMessage::request(
        ClientRequest::PingRequest(PingRequest::default()),
        RequestId::Number(12),
    );
    inbound
        .unbounded_send(message_with_reply_wire_client(
            "mcp.v1.server.filesystem.person.ana.ping",
            confined_inbox(),
            &accepted,
        ))
        .unwrap();
    drop(inbound);

    let received = transport.receive().await.expect("accepted delivery");
    let ClientJsonRpcMessage::Request(request) = received else {
        panic!("expected accepted request");
    };
    assert_eq!(request.id, RequestId::Number(12));

    let rejected_reply = transport
        .send(ServerJsonRpcMessage::response(
            ServerResult::empty(()),
            RequestId::Number(11),
        ))
        .await;
    assert!(matches!(rejected_reply, Err(NatsTransportError::MissingReplySubject)));

    transport
        .send(ServerJsonRpcMessage::response(
            ServerResult::empty(()),
            RequestId::Number(12),
        ))
        .await
        .unwrap();
    assert_eq!(nats.published_messages(), vec![confined_inbox()]);
}

#[tokio::test]
async fn principal_server_does_not_record_unconfined_reply_inboxes() {
    let nats = AdvancedMockNatsClient::new();
    let inbound = nats.inject_messages();
    let mut transport = NatsTransport::for_server_principal(
        nats.clone(),
        &config(),
        McpPeerId::new("filesystem").unwrap(),
        McpPeerId::new("desktop").unwrap(),
        caller(),
    )
    .await
    .unwrap();
    let rejected = ClientJsonRpcMessage::request(
        ClientRequest::PingRequest(PingRequest::default()),
        RequestId::Number(21),
    );
    for reply in [
        "_INBOX.desktop.1",
        "_INBOX.person.bea.nuid.1",
        "_INBOX.person.ana",
        "_INBOX.nuid.1",
        "_INBOX.>",
        "mcp.v1.client.desktop.person.ana.ping",
        "_INBOX.person.ana.>",
    ] {
        inbound
            .unbounded_send(message_with_reply_wire_client(
                "mcp.v1.server.filesystem.person.ana.ping",
                reply,
                &rejected,
            ))
            .unwrap();
    }
    inbound
        .unbounded_send(message_wire_client(
            "mcp.v1.server.filesystem.person.ana.ping",
            &rejected,
        ))
        .unwrap();
    let accepted = ClientJsonRpcMessage::request(
        ClientRequest::PingRequest(PingRequest::default()),
        RequestId::Number(22),
    );
    inbound
        .unbounded_send(message_with_reply_wire_client(
            "mcp.v1.server.filesystem.person.ana.ping",
            confined_inbox(),
            &accepted,
        ))
        .unwrap();
    drop(inbound);

    let received = transport.receive().await.expect("accepted delivery");
    let ClientJsonRpcMessage::Request(request) = received else {
        panic!("expected accepted request");
    };
    assert_eq!(request.id, RequestId::Number(22));

    let rejected_reply = transport
        .send(ServerJsonRpcMessage::response(
            ServerResult::empty(()),
            RequestId::Number(21),
        ))
        .await;
    assert!(matches!(rejected_reply, Err(NatsTransportError::MissingReplySubject)));
    assert!(nats.published_messages().is_empty());
}

#[tokio::test]
async fn legacy_client_constructor_still_uses_the_unscoped_wire() {
    let nats = AdvancedMockNatsClient::new();
    let _inbound = nats.inject_messages();
    let mut transport = NatsTransport::for_client(
        nats.clone(),
        &config(),
        McpPeerId::new("desktop").unwrap(),
        McpPeerId::new("filesystem").unwrap(),
    )
    .await
    .unwrap();
    let notification = ClientJsonRpcMessage::notification(rmcp::model::ClientNotification::InitializedNotification(
        Default::default(),
    ));

    transport.send(notification).await.unwrap();

    assert_eq!(
        nats.published_messages(),
        vec!["mcp.v1.server.filesystem.notifications.initialized"]
    );
    assert_eq!(nats.subscribed_to(), vec!["mcp.v1.client.desktop.>"]);
}
