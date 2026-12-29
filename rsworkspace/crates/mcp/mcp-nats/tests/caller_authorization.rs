#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Static broker users that copy draft ADR 0087 Decision 6 MCP grant shapes.
//! These are not minted callout grants.

use std::io::Read;
use std::time::Duration;

use async_nats::{Client, ServerError};
use futures::{FutureExt, StreamExt};
use mcp_nats::nats::subjects::{
    CallerClientSubscribeSubject, CallerInboxPrefix, CallerInboxSubscribeSubject, CallerServerPublishSubject, McpRole,
    PeerSubject, PrincipalPeerSubject, PrincipalReplyInbox,
};
use mcp_nats::{McpPeerId, McpPrefix};
use tokio::sync::mpsc::{Receiver, Sender, channel};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::test_support::{CoreTestServer, confirm_subscribed};

const BOUND: Duration = Duration::from_secs(15);
const CLIENT_ID: &str = "desktop";
const SERVER_ID: &str = "filesystem";
const FIXTURE_USER: &str = "fixture";
/// Decision 6 lists no MCP inbox publish grant. Bounded `allow_responses` is
/// extra test-broker authority so a caller can answer a delivered callback.
/// NATS does not confine that temporary reply permission to the caller's inbox;
/// the callback publisher must choose a reply under [`CallerInboxPrefix`], and
/// the transport still discards foreign inboxes. This is not a minted grant.
const CALLBACK_RESPONSE_MAX: u8 = 1;
const CALLBACK_RESPONSE_TTL: &str = "15s";

fn prefix() -> McpPrefix {
    McpPrefix::new("mcp").unwrap()
}

fn caller() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "ana").unwrap()
}

fn other_caller() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "bea").unwrap()
}

fn peer(id: &str) -> McpPeerId {
    McpPeerId::new(id).unwrap()
}

fn principal_route(role: McpRole, peer_id: &str, caller: &SubjectPrincipal, method: &str) -> String {
    PrincipalPeerSubject::for_method(&prefix(), role, &peer(peer_id), caller, method)
        .unwrap()
        .to_string()
}

fn legacy_route(role: McpRole, peer_id: &str, method: &str) -> String {
    PeerSubject::for_method(&prefix(), role, &peer(peer_id), method)
        .unwrap()
        .to_string()
}

fn ephemeral_secret() -> String {
    let mut bytes = [0_u8; 24];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .expect("read broker secret");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn caller_user(name: &str, password: &str, principal: &SubjectPrincipal) -> String {
    let publish = CallerServerPublishSubject::new(&prefix(), principal).unwrap();
    let subscribe = CallerClientSubscribeSubject::new(&prefix(), principal).unwrap();
    let inbox = CallerInboxSubscribeSubject::new(principal);
    format!(
        r#"{{
            user: {name}
            password: "{password}"
            permissions: {{
                publish: ["{publish}"]
                subscribe: ["{subscribe}", "{inbox}"]
                allow_responses: {{ max: {CALLBACK_RESPONSE_MAX}, expires: "{CALLBACK_RESPONSE_TTL}" }}
            }}
        }}"#
    )
}

fn broker_config(ana_secret: &str, fixture_secret: &str) -> String {
    format!(
        r#"
        authorization {{
            users: [
                {ana}
                {{ user: {FIXTURE_USER}, password: "{fixture_secret}" }}
            ]
        }}
        "#,
        ana = caller_user("ana", ana_secret, &caller()),
    )
}

struct RestrictedClient {
    client: Client,
    errors: Receiver<ServerError>,
}

async fn connect_restricted(
    address: &str,
    user: &str,
    password: String,
    principal: &SubjectPrincipal,
) -> RestrictedClient {
    let inbox = CallerInboxPrefix::new(principal).unwrap();
    let (send, errors) = channel(32);
    let client = async_nats::ConnectOptions::new()
        .user_and_password(user.to_owned(), password)
        .custom_inbox_prefix(inbox.as_str())
        .event_callback(move |event| capture_server_error(send.clone(), event))
        .connect(address)
        .await
        .unwrap();
    RestrictedClient { client, errors }
}

async fn capture_server_error(send: Sender<ServerError>, event: async_nats::Event) {
    if let async_nats::Event::ServerError(error) = event {
        let _ = send.send(error).await;
    }
}

async fn connect_fixture(address: &str, password: String) -> Client {
    async_nats::ConnectOptions::new()
        .user_and_password(FIXTURE_USER.to_owned(), password)
        .connect(address)
        .await
        .unwrap()
}

async fn next_message(subscription: &mut async_nats::Subscriber) -> async_nats::Message {
    tokio::time::timeout(BOUND, subscription.next())
        .await
        .expect("delivery stayed within the bound")
        .expect("subscription closed")
}

fn expect_no_delivery(subscription: &mut async_nats::Subscriber) {
    if let Some(Some(message)) = subscription.next().now_or_never() {
        panic!("forbidden subject delivered {message:?}");
    }
}

async fn recv_permission_error(errors: &mut Receiver<ServerError>) -> ServerError {
    tokio::time::timeout(BOUND, errors.recv())
        .await
        .expect("permission error stayed within the bound")
        .expect("permission error channel closed")
}

fn assert_publish_denied(error: &ServerError, subject: &str) {
    assert_eq!(
        error,
        &ServerError::Other(format!("Permissions Violation for Publish to \"{subject}\""))
    );
}

fn assert_subscribe_denied(error: &ServerError, subject: &str) {
    assert_eq!(
        error,
        &ServerError::Other(format!("Permissions Violation for Subscription to \"{subject}\""))
    );
}

async fn denied_publish(caller: &mut RestrictedClient, fixture: &Client, forbidden: &str, allowed: &str) {
    let mut allowed_sub = fixture.subscribe(allowed.to_owned()).await.unwrap();
    let mut forbidden_sub = fixture.subscribe(forbidden.to_owned()).await.unwrap();
    confirm_subscribed(fixture).await.unwrap();

    caller
        .client
        .publish(forbidden.to_owned(), b"denied".as_slice().into())
        .await
        .unwrap();
    caller
        .client
        .publish(allowed.to_owned(), b"barrier".as_slice().into())
        .await
        .unwrap();
    caller.client.flush().await.unwrap();

    let delivered = next_message(&mut allowed_sub).await;
    assert_eq!(delivered.payload.as_ref(), b"barrier");
    expect_no_delivery(&mut forbidden_sub);
    assert_publish_denied(&recv_permission_error(&mut caller.errors).await, forbidden);
}

async fn denied_subscription(caller: &mut RestrictedClient, fixture: &Client, forbidden: &str, allowed: &str) {
    // The permitted SUB must precede the forbidden SUB: the server reads one
    // connection in order, so the exact permission error proves the allowed
    // subscription is registered before the fixture publishes.
    let mut allowed_sub = caller.client.subscribe(allowed.to_owned()).await.unwrap();
    let mut forbidden_sub = caller.client.subscribe(forbidden.to_owned()).await.unwrap();
    caller.client.flush().await.unwrap();
    assert_subscribe_denied(&recv_permission_error(&mut caller.errors).await, forbidden);

    // Probe a concrete member of the denied subscription, never a wildcard address.
    let probe = forbidden.strip_suffix('>').map(|prefix| format!("{prefix}ping"));
    fixture
        .publish(
            probe.unwrap_or_else(|| forbidden.to_owned()),
            b"denied".as_slice().into(),
        )
        .await
        .unwrap();
    fixture
        .publish(allowed.to_owned(), b"barrier".as_slice().into())
        .await
        .unwrap();
    fixture.flush().await.unwrap();

    let delivered = next_message(&mut allowed_sub).await;
    assert_eq!(delivered.payload.as_ref(), b"barrier");
    expect_no_delivery(&mut forbidden_sub);
}

#[tokio::test]
async fn caller_grant_allows_own_request_callback_delivery_and_inbox_use() {
    let ana_secret = ephemeral_secret();
    let fixture_secret = ephemeral_secret();
    let broker = CoreTestServer::start_with_config(&broker_config(&ana_secret, &fixture_secret)).await;
    tokio::time::timeout(BOUND, async {
        let mut ana = connect_restricted(broker.address(), "ana", ana_secret, &caller()).await;
        let fixture = connect_fixture(broker.address(), fixture_secret).await;

        let request_subject = principal_route(McpRole::Server, SERVER_ID, &caller(), "tools/list");
        let callback_subject = principal_route(McpRole::Client, CLIENT_ID, &caller(), "ping");
        let inbox_grant = CallerInboxSubscribeSubject::new(&caller());
        let inbox_prefix = CallerInboxPrefix::new(&caller()).unwrap();

        let mut requests = fixture.subscribe(request_subject.clone()).await.unwrap();
        let mut callbacks = ana
            .client
            .subscribe(
                CallerClientSubscribeSubject::new(&prefix(), &caller())
                    .unwrap()
                    .to_string(),
            )
            .await
            .unwrap();
        let mut inbox = ana.client.subscribe(inbox_grant.to_string()).await.unwrap();
        confirm_subscribed(&fixture).await.unwrap();

        let reply_inbox = ana.client.new_inbox();
        assert!(
            PrincipalReplyInbox::confined_to(&reply_inbox, &caller()),
            "caller inbox prefix must stay under {inbox_prefix}"
        );
        ana.client
            .publish_with_reply(
                request_subject.clone(),
                reply_inbox.clone(),
                b"own-request".as_slice().into(),
            )
            .await
            .unwrap();
        ana.client.flush().await.unwrap();

        // Receipt on the confirmed fixture subscription proves every earlier
        // caller SUB, including the callback and inbox subscriptions.
        let request = next_message(&mut requests).await;
        assert_eq!(request.payload.as_ref(), b"own-request");
        let reply_to = request.reply.expect("own request omitted its reply inbox");
        assert_eq!(reply_to.as_str(), reply_inbox);
        fixture
            .publish(reply_to, b"own-response".as_slice().into())
            .await
            .unwrap();
        fixture.flush().await.unwrap();
        let response = next_message(&mut inbox).await;
        assert_eq!(response.payload.as_ref(), b"own-response");
        assert_eq!(response.subject.as_str(), reply_inbox);

        let callback_reply = format!("{inbox_prefix}.callback");
        let mut callback_replies = fixture.subscribe(callback_reply.clone()).await.unwrap();
        confirm_subscribed(&fixture).await.unwrap();
        fixture
            .publish_with_reply(
                callback_subject,
                callback_reply.clone(),
                b"callback-request".as_slice().into(),
            )
            .await
            .unwrap();
        fixture.flush().await.unwrap();
        let callback = next_message(&mut callbacks).await;
        assert_eq!(callback.payload.as_ref(), b"callback-request");
        ana.client
            .publish(
                callback.reply.expect("callback omitted its reply inbox"),
                b"callback-response".as_slice().into(),
            )
            .await
            .unwrap();
        ana.client.flush().await.unwrap();
        let callback_response = next_message(&mut callback_replies).await;
        assert_eq!(callback_response.payload.as_ref(), b"callback-response");
        // One delivery authorizes one response. A second send must be refused.
        denied_publish(&mut ana, &fixture, &callback_reply, &request_subject).await;
    })
    .await
    .expect("allowed caller grant traffic stayed within the bound");
}

#[tokio::test]
async fn caller_grant_refuses_foreign_wrong_direction_legacy_and_unsolicited_inbox_traffic() {
    let ana_secret = ephemeral_secret();
    let fixture_secret = ephemeral_secret();
    let broker = CoreTestServer::start_with_config(&broker_config(&ana_secret, &fixture_secret)).await;
    tokio::time::timeout(BOUND, async {
        let mut ana = connect_restricted(broker.address(), "ana", ana_secret, &caller()).await;
        let fixture = connect_fixture(broker.address(), fixture_secret).await;

        let own_request = principal_route(McpRole::Server, SERVER_ID, &caller(), "ping");
        let own_callback = principal_route(McpRole::Client, CLIENT_ID, &caller(), "ping");
        let foreign_request = principal_route(McpRole::Server, SERVER_ID, &other_caller(), "ping");
        let foreign_callback = principal_route(McpRole::Client, CLIENT_ID, &other_caller(), "ping");
        let own_server_subscribe = format!("mcp.v1.server.{SERVER_ID}.{}.>", caller());
        let legacy_request = legacy_route(McpRole::Server, SERVER_ID, "ping");
        let legacy_callback = format!("mcp.v1.client.{CLIENT_ID}.>");
        let own_inbox = format!("{}.nuid", CallerInboxPrefix::new(&caller()).unwrap());
        let foreign_inbox = format!("{}.nuid", CallerInboxPrefix::new(&other_caller()).unwrap());
        let foreign_inbox_grant = CallerInboxSubscribeSubject::new(&other_caller()).to_string();

        denied_publish(&mut ana, &fixture, &foreign_request, &own_request).await;
        denied_publish(&mut ana, &fixture, &legacy_request, &own_request).await;
        denied_publish(&mut ana, &fixture, &own_callback, &own_request).await;
        denied_publish(&mut ana, &fixture, &own_inbox, &own_request).await;
        denied_publish(&mut ana, &fixture, &foreign_inbox, &own_request).await;
        denied_publish(&mut ana, &fixture, "_INBOX.nuid.1", &own_request).await;

        denied_subscription(&mut ana, &fixture, &foreign_callback, &own_callback).await;
        denied_subscription(&mut ana, &fixture, &foreign_inbox_grant, &own_callback).await;
        denied_subscription(&mut ana, &fixture, "_INBOX.>", &own_callback).await;
        denied_subscription(&mut ana, &fixture, &own_server_subscribe, &own_callback).await;
        denied_subscription(&mut ana, &fixture, &legacy_callback, &own_callback).await;
        denied_subscription(
            &mut ana,
            &fixture,
            &format!("mcp.v1.server.{SERVER_ID}.>"),
            &own_callback,
        )
        .await;
    })
    .await
    .expect("caller grant refusals stayed within the bound");
}
