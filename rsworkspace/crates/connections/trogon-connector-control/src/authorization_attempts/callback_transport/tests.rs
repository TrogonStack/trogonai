#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_nats::HeaderMap;
use buffa::Message as _;
use nkeys::XKey;
use tokio::sync::oneshot;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};

use super::*;
use crate::authorization_attempts::callback_gateway::{
    CallbackIngress, CallbackIngressReply, CallbackServicePool, GatewayCallbackRequest, RotatingStateVerifier,
    SingleTenantStateAuthority, StateKeyring, StaticAttemptProjectDirectory, StaticXkeyRegistration,
    VerifiedGatewaySession,
};
use crate::authorization_attempts::{CallbackOutcome, ClaimedCallback};
use crate::consent_redirect::ConsentStateAudience;

const TENANT: &str = "tenant";
const GATEWAY: &str = "console-gateway";
const PRINCIPAL: &str = "person";
const QUERY: &str = "state=signed-state&code=authorization-code&iss=https%3A%2F%2Fissuer.example.invalid";
const COOKIE: &str = "other=1; __Host-trogon_connector_oauth=browser-binding";

#[derive(Clone)]
struct RecordingHandler {
    requests: Arc<Mutex<Vec<GatewayCallbackRequestSnapshot>>>,
    reply: Arc<Mutex<CallbackIngressReply>>,
}

#[derive(Clone, Debug, PartialEq)]
struct GatewayCallbackRequestSnapshot {
    raw_query: String,
    cookie_header: Option<String>,
    tenant: Option<String>,
    principal: Option<String>,
}

impl RecordingHandler {
    fn new(reply: CallbackIngressReply) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            reply: Arc::new(Mutex::new(reply)),
        }
    }

    fn requests(&self) -> Vec<GatewayCallbackRequestSnapshot> {
        self.requests.lock().expect("requests").clone()
    }

    fn set_reply(&self, reply: CallbackIngressReply) {
        *self.reply.lock().expect("reply") = reply;
    }
}

impl CallbackHandoffHandler for RecordingHandler {
    async fn deliver(&self, request: GatewayCallbackRequest) -> Option<CallbackIngressReply> {
        self.requests
            .lock()
            .expect("requests")
            .push(GatewayCallbackRequestSnapshot {
                raw_query: request.raw_query,
                cookie_header: request.cookie_header,
                tenant: request
                    .session
                    .as_ref()
                    .map(|session| session.tenant_account_id().to_owned()),
                principal: request
                    .session
                    .as_ref()
                    .map(|session| session.principal_id().to_owned()),
            });
        Some(self.reply.lock().expect("reply").clone())
    }
}

struct Fixture {
    _server: JetStreamTestServer,
    receiver_client: async_nats::Client,
    edge_client: async_nats::Client,
    route: CallbackHandoffRoute,
    gateway: GatewayCallbackXkey,
    receiver: CallbackReceiverXkey,
    registry: StaticCallbackCallerRegistry,
}

async fn fixture() -> Fixture {
    let server = JetStreamTestServer::start().await;
    let receiver_client = server.client().await;
    let route = CallbackHandoffRoute::new(TENANT, GATEWAY).expect("route");
    let config = trogon_nats::NatsConfig::from_url(server.address()).with_tls(trogon_nats::NatsTls::Disabled);
    let edge_client =
        trogon_nats::connect_with_inbox_prefix(&config, Duration::from_secs(5), &route.inbox_prefix().expect("inbox"))
            .await
            .expect("edge client");
    let gateway = GatewayCallbackXkey::from_seed(&XKey::new().seed().expect("gateway seed")).expect("gateway");
    let receiver = CallbackReceiverXkey::from_seed(&XKey::new().seed().expect("receiver seed")).expect("receiver");
    let mut registry = StaticCallbackCallerRegistry::new();
    registry
        .insert(RegisteredCallbackCaller::new(TENANT, GATEWAY, gateway.pin()).expect("caller"))
        .expect("registered");
    Fixture {
        _server: server,
        receiver_client,
        edge_client,
        route,
        gateway,
        receiver,
        registry,
    }
}

impl Fixture {
    fn edge(&self) -> TrustedCallbackEdge<StaticXkeyRegistration> {
        TrustedCallbackEdge::new(
            self.edge_client.clone(),
            self.route.clone(),
            self.gateway.clone(),
            self.receiver.pin(),
            StaticXkeyRegistration::new([self.gateway.public_key()]),
        )
    }

    async fn spawn_receiver(
        &self,
        handler: impl CallbackHandoffHandler + 'static,
    ) -> (oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
        let server = CallbackHandoffServer::bind(
            self.receiver_client.clone(),
            handler,
            self.registry.clone(),
            self.receiver.clone(),
            8,
        )
        .await
        .expect("bind");
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = server
                .run(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        (stop, task)
    }

    fn raw_request(&self, sealed: Vec<u8>) -> Vec<u8> {
        attempts_v1::DeliverCallbackRequest {
            xkey_sealed_request: sealed,
        }
        .encode_to_vec()
    }

    fn seal(&self, request: &attempts_v1::CallbackHandoffRequest) -> Vec<u8> {
        wire::seal_request(request, &self.gateway, &self.receiver.pin()).expect("seal")
    }

    async fn send_raw(&self, payload: Vec<u8>, headers: Option<HeaderMap>) -> async_nats::Message {
        let headers = headers.unwrap_or_default();
        self.edge_client
            .request_with_headers(self.route.subject(), headers, payload.into())
            .await
            .expect("raw response")
    }

    fn open_reply(&self, message: &async_nats::Message) -> CallbackIngressReply {
        let response =
            attempts_v1::DeliverCallbackResponse::decode_from_slice(&message.payload).expect("response envelope");
        wire::open_reply(&response.xkey_sealed_reply, &self.gateway, &self.receiver.pin()).expect("open reply")
    }
}

fn handoff_request(tenant: &str, principal: &str) -> attempts_v1::CallbackHandoffRequest {
    attempts_v1::CallbackHandoffRequest {
        tenant_account_id: tenant.to_owned(),
        principal_id: principal.to_owned(),
        raw_query: QUERY.to_owned(),
        cookie_header: COOKIE.to_owned(),
    }
}

fn claimed_staged() -> CallbackIngressReply {
    CallbackIngressReply::Claimed(ClaimedCallback {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        },
        connection_id: types::ConnectionId {
            value: "connection".to_owned(),
        },
        stream_revision: 7,
        outcome: CallbackOutcome::ExchangeStaged {
            staged_bundle_ref: SecretVersionRef {
                secret: SecretRef { id: "a".repeat(43) }.into(),
                version: 3,
            },
        },
    })
}

fn claimed_failed() -> CallbackIngressReply {
    CallbackIngressReply::Claimed(ClaimedCallback {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        },
        connection_id: types::ConnectionId {
            value: "connection".to_owned(),
        },
        stream_revision: 8,
        outcome: CallbackOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::ProviderAuthorizationError,
            provider_error: Some(attempts_v1::ProviderOauthError::AccessDenied),
        },
    })
}

fn claimed_unknown() -> CallbackIngressReply {
    CallbackIngressReply::Claimed(ClaimedCallback {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt".to_owned(),
        },
        connection_id: types::ConnectionId {
            value: "connection".to_owned(),
        },
        stream_revision: 9,
        outcome: CallbackOutcome::OutcomeUnknown,
    })
}

#[tokio::test]
async fn sealed_handoff_delivers_the_verified_session_and_claimed_reply() {
    let fixture = fixture().await;
    let handler = RecordingHandler::new(claimed_staged());
    let (stop, task) = fixture.spawn_receiver(handler.clone()).await;
    let edge = fixture.edge();

    let reply = edge
        .deliver(
            VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session"),
            Some(COOKIE.to_owned()),
            QUERY,
        )
        .await
        .expect("deliver");

    assert_eq!(reply, claimed_staged());
    let requests = handler.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].raw_query, QUERY);
    assert_eq!(requests[0].cookie_header.as_deref(), Some(COOKIE));
    assert_eq!(requests[0].tenant.as_deref(), Some(TENANT));
    assert_eq!(requests[0].principal.as_deref(), Some(PRINCIPAL));

    let _ = stop.send(());
    task.await.expect("receiver stops");
}

#[tokio::test]
async fn failure_and_unknown_outcomes_round_trip_through_the_sealed_reply() {
    let fixture = fixture().await;
    let handler = RecordingHandler::new(claimed_failed());
    let (stop, task) = fixture.spawn_receiver(handler.clone()).await;
    let edge = fixture.edge();

    let reply = edge
        .deliver(
            VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session"),
            Some(COOKIE.to_owned()),
            QUERY,
        )
        .await
        .expect("deliver");
    assert_eq!(reply, claimed_failed());

    handler.set_reply(claimed_unknown());
    let reply = edge
        .deliver(
            VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session"),
            Some(COOKIE.to_owned()),
            QUERY,
        )
        .await
        .expect("deliver");
    assert_eq!(reply, claimed_unknown());

    let _ = stop.send(());
    task.await.expect("receiver stops");
}

#[tokio::test]
async fn raw_subject_and_header_tokens_never_become_the_session_principal() {
    let fixture = fixture().await;
    let handler = RecordingHandler::new(CallbackIngressReply::Neutral);
    let (stop, task) = fixture.spawn_receiver(handler.clone()).await;

    let sealed = fixture.seal(&handoff_request(TENANT, PRINCIPAL));
    let mut headers = HeaderMap::new();
    headers.insert("X-Principal", "attacker");
    headers.insert("X-Tenant", "other");
    let response = fixture.send_raw(fixture.raw_request(sealed), Some(headers)).await;
    assert_eq!(fixture.open_reply(&response), CallbackIngressReply::Neutral);

    let requests = handler.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].principal.as_deref(), Some(PRINCIPAL));
    assert_ne!(requests[0].principal.as_deref(), Some(GATEWAY));
    assert_eq!(requests[0].tenant.as_deref(), Some(TENANT));

    let _ = stop.send(());
    task.await.expect("receiver stops");
}

#[tokio::test]
async fn an_unregistered_caller_and_a_wrong_sender_xkey_get_no_dispatch() {
    let fixture = fixture().await;
    let handler = RecordingHandler::new(CallbackIngressReply::Neutral);
    let (stop, task) = fixture.spawn_receiver(handler.clone()).await;

    let other_route = CallbackHandoffRoute::new("other-tenant", GATEWAY).expect("route");
    let config = trogon_nats::NatsConfig::from_url(fixture._server.address()).with_tls(trogon_nats::NatsTls::Disabled);
    let other_client = trogon_nats::connect_with_inbox_prefix(
        &config,
        Duration::from_secs(5),
        &other_route.inbox_prefix().expect("inbox"),
    )
    .await
    .expect("client");
    let sealed = fixture.seal(&handoff_request("other-tenant", PRINCIPAL));
    let payload = fixture.raw_request(sealed);
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        other_client.request(other_route.subject(), payload.into()),
    )
    .await;
    assert!(result.is_err(), "an unregistered tenant gets no reply");

    let attacker = GatewayCallbackXkey::from_seed(&XKey::new().seed().expect("seed")).expect("attacker");
    let sealed =
        wire::seal_request(&handoff_request(TENANT, PRINCIPAL), &attacker, &fixture.receiver.pin()).expect("seal");
    let response = fixture.send_raw(fixture.raw_request(sealed), None).await;
    assert_eq!(fixture.open_reply(&response), CallbackIngressReply::Neutral);
    assert!(handler.requests().is_empty());

    let _ = stop.send(());
    task.await.expect("receiver stops");
}

#[tokio::test]
async fn an_inner_tenant_mismatch_and_malformed_envelopes_are_neutral_without_dispatch() {
    let fixture = fixture().await;
    let handler = RecordingHandler::new(CallbackIngressReply::Neutral);
    let (stop, task) = fixture.spawn_receiver(handler.clone()).await;

    let sealed = fixture.seal(&handoff_request("other-tenant", PRINCIPAL));
    let response = fixture.send_raw(fixture.raw_request(sealed), None).await;
    assert_eq!(fixture.open_reply(&response), CallbackIngressReply::Neutral);

    let mut oversized = handoff_request(TENANT, PRINCIPAL);
    oversized.raw_query = "x".repeat(MAX_HANDOFF_QUERY_BYTES + 1);
    let sealed = fixture.seal(&oversized);
    let response = fixture.send_raw(fixture.raw_request(sealed), None).await;
    assert_eq!(fixture.open_reply(&response), CallbackIngressReply::Neutral);

    let payload = attempts_v1::DeliverCallbackRequest {
        xkey_sealed_request: vec![0; MAX_DELIVER_CALLBACK_REQUEST_BYTES],
    }
    .encode_to_vec();
    let response = fixture.send_raw(payload, None).await;
    assert_eq!(fixture.open_reply(&response), CallbackIngressReply::Neutral);
    assert!(handler.requests().is_empty());

    let _ = stop.send(());
    task.await.expect("receiver stops");
}

#[tokio::test]
async fn an_unregistered_subject_gets_no_reply_and_a_wrong_reply_inbox_is_dropped() {
    let fixture = fixture().await;
    let handler = RecordingHandler::new(CallbackIngressReply::Neutral);
    let (stop, task) = fixture.spawn_receiver(handler.clone()).await;

    let unregistered_route = CallbackHandoffRoute::new(TENANT, "other-gateway").expect("route");
    let config = trogon_nats::NatsConfig::from_url(fixture._server.address()).with_tls(trogon_nats::NatsTls::Disabled);
    let client = trogon_nats::connect_with_inbox_prefix(
        &config,
        Duration::from_secs(5),
        &unregistered_route.inbox_prefix().expect("inbox"),
    )
    .await
    .expect("client");
    let sealed = fixture.seal(&handoff_request(TENANT, PRINCIPAL));
    let payload = fixture.raw_request(sealed);
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        client.request(unregistered_route.subject(), payload.into()),
    )
    .await;
    assert!(result.is_err(), "unregistered caller must get no reply");

    let bad_inbox = trogon_nats::connect_with_inbox_prefix(
        &config,
        Duration::from_secs(5),
        &trogon_nats::DottedNatsToken::new("_INBOX.attacker").expect("inbox"),
    )
    .await
    .expect("client");
    let sealed = fixture.seal(&handoff_request(TENANT, PRINCIPAL));
    let payload = fixture.raw_request(sealed);
    let result = tokio::time::timeout(
        Duration::from_millis(500),
        bad_inbox.request(fixture.route.subject(), payload.into()),
    )
    .await;
    assert!(result.is_err(), "out-of-scope reply inbox must get no reply");
    assert!(handler.requests().is_empty());

    let _ = stop.send(());
    task.await.expect("receiver stops");
}

#[tokio::test]
async fn edge_rejects_a_tenant_mismatch_and_short_circuits_missing_cookies() {
    let fixture = fixture().await;
    let edge = fixture.edge();
    let mismatch = edge
        .deliver(
            VerifiedGatewaySession::from_verified_session("other", PRINCIPAL).expect("session"),
            Some(COOKIE.to_owned()),
            QUERY,
        )
        .await;
    assert!(matches!(mismatch, Err(CallbackEdgeError::TenantMismatch)));

    let no_cookie = edge
        .deliver(
            VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session"),
            None,
            QUERY,
        )
        .await
        .expect("neutral");
    assert_eq!(no_cookie, CallbackIngressReply::Neutral);
}

#[tokio::test]
async fn edge_without_a_registered_sender_is_refused_before_publish() {
    let fixture = fixture().await;
    let edge = TrustedCallbackEdge::new(
        fixture.edge_client.clone(),
        fixture.route.clone(),
        fixture.gateway.clone(),
        fixture.receiver.pin(),
        StaticXkeyRegistration::new([]),
    );
    let result = edge
        .deliver(
            VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session"),
            Some(COOKIE.to_owned()),
            QUERY,
        )
        .await;
    assert!(matches!(result, Err(CallbackEdgeError::SenderNotRegistered)));
}

#[tokio::test]
async fn zero_receiver_capacity_is_refused_at_bind() {
    let fixture = fixture().await;
    let result = CallbackHandoffServer::bind(
        fixture.receiver_client.clone(),
        RecordingHandler::new(CallbackIngressReply::Neutral),
        fixture.registry.clone(),
        fixture.receiver.clone(),
        0,
    )
    .await;
    assert!(matches!(result, Err(CallbackHandoffServerError::Capacity)));
}

#[tokio::test]
async fn the_real_callback_ingress_composes_as_the_receiver_handler() {
    let fixture = fixture().await;
    let verifier = SingleTenantStateAuthority::new(
        TENANT,
        RotatingStateVerifier::new(
            StateKeyring::new(),
            ConsentStateAudience {
                environment: "test".to_owned(),
                callback_host: "console.example.invalid".to_owned(),
            },
        ),
    );
    let ingress = CallbackIngress::new(
        verifier,
        StaticAttemptProjectDirectory::new(),
        CallbackServicePool::new(),
    );
    let (stop, task) = fixture.spawn_receiver(ingress).await;
    let edge = fixture.edge();

    let reply = edge
        .deliver(
            VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session"),
            Some(COOKIE.to_owned()),
            QUERY,
        )
        .await
        .expect("deliver");
    assert_eq!(reply, CallbackIngressReply::Neutral);

    let _ = stop.send(());
    task.await.expect("receiver stops");
}

#[test]
fn route_and_subject_are_scoped_and_exact() {
    let route = CallbackHandoffRoute::new(TENANT, GATEWAY).expect("route");
    assert_eq!(
        route.subject(),
        "tenant.connections.v1.service.console-gateway.CallbackHandoffService.DeliverCallback"
    );
    assert_eq!(
        route.inbox_prefix().expect("inbox").as_str(),
        "_INBOX.tenant.service.console-gateway"
    );
    let parsed = CallbackHandoffSubject::parse(&route.subject()).expect("subject");
    assert_eq!(parsed.tenant().as_str(), TENANT);
    assert_eq!(parsed.gateway_service().as_str(), GATEWAY);
    assert!(
        CallbackHandoffSubject::parse("tenant.connections.v1.service.console-gateway.Wrong.DeliverCallback").is_err()
    );
    assert!(
        CallbackHandoffSubject::parse(
            "tenant.connections.v1.person.console-gateway.CallbackHandoffService.DeliverCallback"
        )
        .is_err()
    );
}

#[test]
fn handoff_reply_rejects_inconsistent_failure_facts() {
    let failed = attempts_v1::CallbackHandoffReply {
        result: Some(attempts_v1::__buffa::oneof::callback_handoff_reply::Result::Claimed(
            Box::new(attempts_v1::ClaimedCallbackHandoff {
                attempt_id: types::AuthorizationAttemptId {
                    value: "attempt".to_owned(),
                }
                .into(),
                connection_id: types::ConnectionId {
                    value: "connection".to_owned(),
                }
                .into(),
                stream_revision: 1,
                outcome: Some(attempts_v1::__buffa::oneof::claimed_callback_handoff::Outcome::Failed(
                    Box::new(attempts_v1::CallbackFailed {
                        reason: attempts_v1::AuthorizationFailureReason::ProviderAuthorizationError.into(),
                        provider_error: None,
                    }),
                )),
            }),
        )),
    };
    let encoded = failed.encode_to_vec();
    let decoded = attempts_v1::CallbackHandoffReply::decode_from_slice(&encoded).expect("decode");
    assert!(matches!(wire::from_wire_reply(decoded), Err(wire::WireError::Invalid)));
}

#[test]
fn neutral_reply_is_the_only_non_claimed_shape() {
    let neutral = attempts_v1::CallbackHandoffReply {
        result: Some(attempts_v1::__buffa::oneof::callback_handoff_reply::Result::Neutral(
            Box::default(),
        )),
    };
    assert_eq!(
        wire::from_wire_reply(neutral).expect("neutral"),
        CallbackIngressReply::Neutral
    );
}
