#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use mcp_nats::nats::subjects::CallerInboxPrefix;
use mcp_nats::{Config, McpPeerId, McpPrefix, NatsTransport, wire};
use rmcp::model::{
    ClientJsonRpcMessage, ClientNotification, ClientRequest, ClientResult, InitializedNotification, JsonRpcMessage,
    ListToolsRequest, PaginatedRequestParams, PingRequest, RequestId, ServerJsonRpcMessage, ServerRequest,
    ServerResult,
};
use rmcp::service::{RoleClient, RoleServer};
use rmcp::transport::Transport;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::test_support::{CoreTestServer, confirm_subscribed};
use trogon_nats::{NatsAuth, NatsConfig, NatsTls, connect_with_inbox_prefix};

const BOUND: Duration = Duration::from_secs(15);
const CLIENT_ID: &str = "desktop";
const SERVER_ID: &str = "filesystem";

fn caller() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "ana").unwrap()
}

fn other_caller() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "bea").unwrap()
}

fn config(address: &str) -> Config {
    Config::new(
        McpPrefix::new("mcp").unwrap(),
        NatsConfig::new(vec![address.to_string()], NatsAuth::None).with_tls(NatsTls::Disabled),
    )
}

fn list_tools_request(id: i64) -> ClientJsonRpcMessage {
    ClientJsonRpcMessage::request(
        ClientRequest::ListToolsRequest(ListToolsRequest {
            method: Default::default(),
            params: Some(PaginatedRequestParams::default()),
            extensions: Default::default(),
        }),
        RequestId::Number(id),
    )
}

fn ping_request(id: i64) -> ClientJsonRpcMessage {
    ClientJsonRpcMessage::request(
        ClientRequest::PingRequest(PingRequest::default()),
        RequestId::Number(id),
    )
}

fn initialized_notification() -> ClientJsonRpcMessage {
    ClientJsonRpcMessage::notification(ClientNotification::InitializedNotification(
        InitializedNotification::default(),
    ))
}

fn request_id(message: &ClientJsonRpcMessage) -> RequestId {
    match message {
        JsonRpcMessage::Request(request) => request.id.clone(),
        JsonRpcMessage::Notification(_) | JsonRpcMessage::Response(_) | JsonRpcMessage::Error(_) => {
            panic!("expected request")
        }
    }
}

async fn connect_caller(config: &Config, caller: &SubjectPrincipal) -> async_nats::Client {
    let prefix = CallerInboxPrefix::new(caller).unwrap();
    connect_with_inbox_prefix(config.nats(), BOUND, prefix.as_dotted_token())
        .await
        .unwrap()
}

async fn principal_pair(
    config: &Config,
    caller: SubjectPrincipal,
) -> (
    async_nats::Client,
    async_nats::Client,
    NatsTransport<RoleClient, async_nats::Client>,
    NatsTransport<RoleServer, async_nats::Client>,
) {
    let client_nats = connect_caller(config, &caller).await;
    let server_nats = connect_caller(config, &caller).await;
    let client = NatsTransport::for_client_principal(
        client_nats.clone(),
        config,
        McpPeerId::new(CLIENT_ID).unwrap(),
        McpPeerId::new(SERVER_ID).unwrap(),
        caller.clone(),
    )
    .await
    .unwrap();
    let server = NatsTransport::for_server_principal(
        server_nats.clone(),
        config,
        McpPeerId::new(SERVER_ID).unwrap(),
        McpPeerId::new(CLIENT_ID).unwrap(),
        caller,
    )
    .await
    .unwrap();
    confirm_subscribed(&client_nats).await.unwrap();
    confirm_subscribed(&server_nats).await.unwrap();
    (client_nats, server_nats, client, server)
}

async fn publish_client_message(
    nats: &async_nats::Client,
    subject: &str,
    item: &ClientJsonRpcMessage,
    reply: Option<&str>,
) {
    let encoded = wire::encode_tx::<RoleClient>(item).unwrap();
    match reply {
        Some(reply) => {
            nats.publish_with_reply_and_headers(subject.to_owned(), reply.to_owned(), encoded.headers, encoded.body)
                .await
                .unwrap();
        }
        None => {
            nats.publish_with_headers(subject.to_owned(), encoded.headers, encoded.body)
                .await
                .unwrap();
        }
    }
    nats.flush().await.unwrap();
}

#[tokio::test]
async fn principal_constructors_round_trip_request_response_and_server_callback() {
    let broker = CoreTestServer::start().await;
    tokio::time::timeout(BOUND, async {
        let config = config(broker.address());
        let (_client_nats, _server_nats, mut client, mut server) = principal_pair(&config, caller()).await;

        let ((), response) = tokio::join!(
            async {
                let received = server.receive().await.expect("server request");
                assert_eq!(request_id(&received), RequestId::Number(7));
                server
                    .send(ServerJsonRpcMessage::response(
                        ServerResult::empty(()),
                        RequestId::Number(7),
                    ))
                    .await
                    .unwrap();
            },
            async {
                client.send(list_tools_request(7)).await.unwrap();
                client.receive().await.expect("client response")
            }
        );
        assert!(matches!(response, ServerJsonRpcMessage::Response(reply) if reply.id == RequestId::Number(7)));

        let ((), callback_response) = tokio::join!(
            async {
                let received = client.receive().await.expect("client callback");
                match received {
                    ServerJsonRpcMessage::Request(request) => {
                        assert_eq!(request.id, RequestId::Number(4));
                    }
                    ServerJsonRpcMessage::Response(_)
                    | ServerJsonRpcMessage::Notification(_)
                    | ServerJsonRpcMessage::Error(_) => panic!("expected callback request"),
                }
                client
                    .send(ClientJsonRpcMessage::response(
                        ClientResult::empty(()),
                        RequestId::Number(4),
                    ))
                    .await
                    .unwrap();
            },
            async {
                server
                    .send(ServerJsonRpcMessage::request(
                        ServerRequest::PingRequest(PingRequest::default()),
                        RequestId::Number(4),
                    ))
                    .await
                    .unwrap();
                server.receive().await.expect("server callback response")
            }
        );
        assert!(matches!(callback_response, ClientJsonRpcMessage::Response(reply) if reply.id == RequestId::Number(4)));
    })
    .await
    .expect("principal round trip stayed within the bound");
}

#[tokio::test]
async fn principal_server_skips_foreign_reply_inboxes_and_unsubscribed_caller_routes_until_a_later_delivery() {
    let broker = CoreTestServer::start().await;
    tokio::time::timeout(BOUND, async {
        let config = config(broker.address());
        let (_client_nats, _server_nats, _client, mut server) = principal_pair(&config, caller()).await;

        let foreign_inbox = connect_caller(&config, &other_caller()).await;
        publish_client_message(
            &foreign_inbox,
            "mcp.v1.server.filesystem.person.ana.ping",
            &ping_request(21),
            Some("_INBOX.nuid.1"),
        )
        .await;
        publish_client_message(
            &foreign_inbox,
            "mcp.v1.server.filesystem.person.ana.ping",
            &ping_request(22),
            Some("_INBOX.person.bea.nuid.1"),
        )
        .await;
        publish_client_message(
            &foreign_inbox,
            "mcp.v1.server.filesystem.person.bea.ping",
            &ping_request(23),
            Some("_INBOX.person.ana.nuid.1"),
        )
        .await;
        publish_client_message(
            &foreign_inbox,
            "mcp.v1.server.filesystem.person.ana.notifications.initialized",
            &initialized_notification(),
            None,
        )
        .await;

        let barrier = server.receive().await.expect("positive barrier delivery");
        assert!(
            matches!(barrier, ClientJsonRpcMessage::Notification(_)),
            "foreign reply inboxes and unsubscribed caller routes must be discarded before the later notification"
        );
    })
    .await
    .expect("foreign delivery rejection stayed within the bound");
}
