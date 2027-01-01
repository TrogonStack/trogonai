#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::str::FromStr as _;
use std::sync::{Arc, Mutex};

use async_nats::jetstream::{self, kv};
use buffa::Message as _;
use futures::StreamExt as _;
use nkeys::XKey;
use trogon_connector_control::authorization_attempts::callback_gateway::{
    ConnectionsServiceXkey, ExchangeRoute, GuardedAuthorizationCodeExchanger, GuardedExchangeError,
    NatsAuthorizationCodeExchanger, SecretsServiceXkey, StaticXkeyRegistration, XkeyCallbackSealer,
};
use trogon_connector_control::authorization_attempts::{
    AttemptTransition, AuthorizationAttemptStore, AuthorizationCodeExchanger, BeginAuthorization, CallbackSealer as _,
};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::TokenBundle;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

const ATTEMPT_ID: &str = "attempt";
const CONNECTION_ID: &str = "connection";

#[derive(Debug, thiserror::Error)]
#[error("test failure")]
struct TestError;

fn parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
        }
        .into(),
    }
}

fn release() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: types::ConnectorReleaseId { value: "v1".to_owned() }.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }
        .into(),
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "connector".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn app() -> types::ProviderAppRef {
    types::ProviderAppRef {
        provider_app_id: types::ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent()))),
        }
        .into(),
    }
}

fn capsule_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn callback_binding() -> attempts_v1::CallbackBinding {
    attempts_v1::CallbackBinding {
        state_nonce_id: attempts_v1::StateNonceId {
            value: "nonce".to_owned(),
        }
        .into(),
        state_signing_version: attempts_v1::StateSigningKeyVersion { value: 1 }.into(),
        browser_binding_digest: attempts_v1::BrowserBindingDigest { value: vec![7; 32] }.into(),
        initiator_binding: attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }
        .into(),
    }
}

fn begin_command() -> attempts_v1::BeginAuthorization {
    attempts_v1::BeginAuthorization {
        attempt_id: types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        }
        .into(),
        target: attempts_v1::AuthorizationTarget {
            connection_id: types::ConnectionId {
                value: CONNECTION_ID.to_owned(),
            }
            .into(),
            owner: types::ConnectionOwner {
                owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
                    project_id: parent().project_id,
                }))),
            }
            .into(),
            connector_release: release().into(),
            provider_app: app().into(),
            reconnect: None.into(),
            resource_parent: parent().into(),
            own_grant: None.into(),
        }
        .into(),
        request: attempts_v1::AuthorizationRequest {
            authority: attempts_v1::RequestedAuthority {
                required_scopes: vec![types::ProviderScope {
                    value: "read".to_owned(),
                }],
                optional_scopes: vec![],
            }
            .into(),
            resource: None.into(),
            redirect_uri: attempts_v1::RedirectUri {
                value: "https://console.example.invalid/oauth/callback".to_owned(),
            }
            .into(),
            expected_issuer: types::Issuer {
                value: "https://issuer.example.invalid".to_owned(),
            }
            .into(),
            response_issuer_required: false,
            discovery: None.into(),
        }
        .into(),
        callback: callback_binding().into(),
        capsule_ref: capsule_ref().into(),
        expires_at: buffa_types::google::protobuf::Timestamp {
            seconds: 2_000_000_000,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        resource_parent: parent().into(),
    }
}

fn exchange_request() -> exchange_v1::ExchangeAuthorizationCodeRequest {
    exchange_v1::ExchangeAuthorizationCodeRequest {
        attempt_ref: types::AuthorizationAttemptRef {
            attempt_id: types::AuthorizationAttemptId {
                value: ATTEMPT_ID.to_owned(),
            }
            .into(),
            resource_parent: parent().into(),
        }
        .into(),
        capsule_ref: capsule_ref().into(),
        provider_app: app().into(),
        connector_release: release().into(),
        authorization_server_metadata_digest: None.into(),
        redirect_uri: "https://console.example.invalid/oauth/callback".to_owned(),
        resource: None.into(),
        xkey_sealed_code: b"sealed-code".to_vec(),
        xkey_sealed_state: b"sealed-state".to_vec(),
    }
}

fn staged_response() -> exchange_v1::ExchangeAuthorizationCodeResponse {
    let staged_ref = SecretVersionRef {
        secret: SecretRef { id: "b".repeat(43) }.into(),
        version: 1,
    };
    exchange_v1::ExchangeAuthorizationCodeResponse {
        result: exchange_v1::__buffa::oneof::exchange_authorization_code_response::Result::Staged(Box::new(
            exchange_v1::ExchangeStaged {
                staged_secret_ref: staged_ref.secret.clone(),
                bundle: TokenBundle {
                    secret_version_ref: staged_ref.into(),
                    ..Default::default()
                }
                .into(),
            },
        ))
        .into(),
    }
}

#[test]
fn exchange_route_uses_the_protected_service_scoped_subject_and_inbox() {
    let route = ExchangeRoute::new("tenant", "connections").expect("route");
    assert_eq!(
        route.subject(),
        "tenant.secrets.v1.service.connections.SecretExchangeService.ExchangeAuthorizationCode"
    );
    assert_eq!(
        route.inbox_prefix().expect("inbox").as_str(),
        "_INBOX.tenant.service.connections"
    );
    assert!(ExchangeRoute::new("bad.tenant", "connections").is_err());
    assert!(ExchangeRoute::new("tenant", "bad.>").is_err());
}

#[tokio::test]
async fn nats_exchanger_calls_only_the_protected_exchange_method() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let subject = "tenant.secrets.v1.service.connections.SecretExchangeService.ExchangeAuthorizationCode";
    let mut subscription = client.subscribe(subject).await.expect("subscribe");
    let expected = exchange_request();
    let served = tokio::spawn({
        let client = client.clone();
        let expected = expected.clone();
        async move {
            let message = subscription.next().await.expect("request");
            let request =
                exchange_v1::ExchangeAuthorizationCodeRequest::decode_from_slice(&message.payload).expect("decode");
            assert_eq!(request, expected);
            let reply = message.reply.expect("reply");
            client
                .publish(reply, staged_response().encode_to_vec().into())
                .await
                .expect("publish");
        }
    });
    let route = ExchangeRoute::new("tenant", "connections").expect("route");
    let exchanger = NatsAuthorizationCodeExchanger::new(client, &route).expect("exchanger");

    let response = exchanger.exchange(expected).await.expect("exchange");

    assert_eq!(response, staged_response());
    served.await.expect("served");
}

#[tokio::test]
async fn xkey_sealer_seals_to_the_registered_recipient() {
    let sender = XKey::new();
    let recipient = XKey::new();
    let sender_public = XKey::from_public_key(&sender.public_key()).expect("sender public");
    let sealer = XkeyCallbackSealer::new(
        ConnectionsServiceXkey::from_seed(&sender.seed().expect("seed")).expect("sender"),
        SecretsServiceXkey::from_public_key(&recipient.public_key()).expect("recipient"),
        StaticXkeyRegistration::new([sender.public_key()]),
    );

    let sealed = sealer.seal("code", "state").await.expect("seal");

    assert_eq!(
        recipient
            .open(&sealed.xkey_sealed_code, &sender_public)
            .expect("open code"),
        b"code"
    );
    assert_eq!(
        recipient
            .open(&sealed.xkey_sealed_state, &sender_public)
            .expect("open state"),
        b"state"
    );
}

#[tokio::test]
async fn xkey_sealer_refuses_an_unregistered_sender() {
    let sender = XKey::new();
    let recipient = XKey::new();
    let sealer = XkeyCallbackSealer::new(
        ConnectionsServiceXkey::from_seed(&sender.seed().expect("seed")).expect("sender"),
        SecretsServiceXkey::from_public_key(&recipient.public_key()).expect("recipient"),
        StaticXkeyRegistration::new([XKey::new().public_key()]),
    );

    let error = sealer.seal("code", "state").await.expect_err("unregistered");

    assert!(matches!(
        error,
        trogon_connector_control::authorization_attempts::callback_gateway::ExchangeXkeyError::NotRegistered(_)
    ));
}

async fn fixture() -> (JetStreamTestServer, AuthorizationAttemptStore) {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events = js
        .create_stream(jetstream::stream::Config {
            name: "CALLBACK_ATTEMPT_EVENTS".to_owned(),
            subjects: vec!["callback.attempts.>".to_owned()],
            storage: jetstream::stream::StorageType::File,
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "CALLBACK_ATTEMPT_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let store =
        AuthorizationAttemptStore::new(js, events, snapshots, "callback.attempts", &parent()).expect("attempt store");
    (server, store)
}

async fn begin(store: &AuthorizationAttemptStore) -> u64 {
    store
        .begin(
            CommandId::from_str("00000000-0000-4000-8000-000000000001").expect("command id"),
            &BeginAuthorization::try_from(begin_command()).expect("valid command"),
        )
        .await
        .expect("begin")
}

async fn advance_to_exchanging(store: &AuthorizationAttemptStore) -> u64 {
    let revision = begin(store).await;
    let claim = attempts_v1::ClaimOAuthCallback {
        attempt_id: types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        }
        .into(),
        state_nonce_id: callback_binding().state_nonce_id,
        state_signing_version: callback_binding().state_signing_version,
        browser_binding_digest: callback_binding().browser_binding_digest,
        response_issuer: None.into(),
        initiator_binding: callback_binding().initiator_binding,
        resource_parent: parent().into(),
    };
    let claimed = store
        .transition(
            CommandId::from_str("00000000-0000-4000-8000-000000000002").expect("command id"),
            &AttemptTransition::try_from(claim).expect("valid command"),
            revision,
        )
        .await
        .expect("claim");
    let start = attempts_v1::StartCodeExchange {
        attempt_id: types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        }
        .into(),
        exchange_origin: attempts_v1::ExchangeOrigin {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }
        .into(),
        resource_parent: parent().into(),
    };
    store
        .transition(
            CommandId::from_str("00000000-0000-4000-8000-000000000003").expect("command id"),
            &AttemptTransition::try_from(start).expect("valid command"),
            claimed,
        )
        .await
        .expect("start")
}

#[derive(Clone)]
struct RecordingExchanger {
    calls: Arc<Mutex<Vec<exchange_v1::ExchangeAuthorizationCodeRequest>>>,
}

impl AuthorizationCodeExchanger for RecordingExchanger {
    type Error = TestError;

    async fn exchange(
        &self,
        request: exchange_v1::ExchangeAuthorizationCodeRequest,
    ) -> Result<exchange_v1::ExchangeAuthorizationCodeResponse, Self::Error> {
        self.calls.lock().expect("calls").push(request);
        Ok(staged_response())
    }
}

#[tokio::test]
async fn guarded_exchange_requires_the_committed_exchanging_attempt() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let inner = RecordingExchanger {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let guarded = GuardedAuthorizationCodeExchanger::new(store.clone(), parent(), inner.clone());

    let error = guarded.exchange(exchange_request()).await.expect_err("not exchanging");
    assert!(matches!(error, GuardedExchangeError::Rejected));
    assert_eq!(inner.calls.lock().expect("calls").len(), 0);

    advance_to_exchanging(&store).await;
    let response = guarded.exchange(exchange_request()).await.expect("exchange");
    assert_eq!(response, staged_response());
    assert_eq!(inner.calls.lock().expect("calls").len(), 1);
}

#[tokio::test]
async fn guarded_exchange_rejects_any_mutated_binding_without_sending() {
    let (_server, store) = fixture().await;
    advance_to_exchanging(&store).await;
    let inner = RecordingExchanger {
        calls: Arc::new(Mutex::new(Vec::new())),
    };
    let guarded = GuardedAuthorizationCodeExchanger::new(store.clone(), parent(), inner.clone());

    let mut wrong_redirect = exchange_request();
    wrong_redirect.redirect_uri = "https://attacker.example.invalid/callback".to_owned();
    assert!(matches!(
        guarded.exchange(wrong_redirect).await,
        Err(GuardedExchangeError::Rejected)
    ));

    let mut wrong_capsule = exchange_request();
    wrong_capsule.capsule_ref = SecretRef { id: "c".repeat(43) }.into();
    assert!(matches!(
        guarded.exchange(wrong_capsule).await,
        Err(GuardedExchangeError::Rejected)
    ));

    let mut wrong_parent = exchange_request();
    wrong_parent.attempt_ref = types::AuthorizationAttemptRef {
        attempt_id: types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        }
        .into(),
        resource_parent: types::ProjectResourceParent {
            project_id: ProjectId {
                value: "other".to_owned(),
            }
            .into(),
        }
        .into(),
    }
    .into();
    assert!(matches!(
        guarded.exchange(wrong_parent).await,
        Err(GuardedExchangeError::Rejected)
    ));
    assert_eq!(inner.calls.lock().expect("calls").len(), 0);
}
