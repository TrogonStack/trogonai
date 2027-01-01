#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::str::FromStr as _;
use std::sync::{Arc, Mutex};

use async_nats::jetstream::{self, kv};
use futures::future::BoxFuture;
use nkeys::XKey;
use trogon_connector_control::authorization_attempts::callback_gateway::{
    BrowserBindingKey, BrowserCookie, CallbackIngress, CallbackIngressReply, CallbackServicePool,
    ConnectionsServiceXkey, Ed25519StateSigner, GatewayCallbackRequest, GuardedAuthorizationCodeExchanger,
    HmacCallbackBindings, InitiatorBindingKeys, RotatingStateVerifier, SecretsServiceXkey, SingleTenantStateAuthority,
    StagedCallbackContinuation, StateKeyring, StateSigningKey, StaticAttemptProjectDirectory, StaticXkeyRegistration,
    VerifiedGatewaySession, XkeyCallbackSealer,
};
use trogon_connector_control::authorization_attempts::{
    AttemptStore as _, AuthorizationAttemptStore, AuthorizationCodeExchanger, BeginAuthorization, CallbackError,
    CallbackExchangeRoutes, CallbackService, CallbackSession, PostExchangeRequest,
};
use trogon_connector_control::consent_redirect::{ConsentStateAudience, ConsentStateClaims, ConsentStateSigner as _};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::TokenBundle;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

const ATTEMPT_ID: &str = "attempt";
const CONNECTION_ID: &str = "connection";
const TENANT: &str = "tenant";
const PRINCIPAL: &str = "person";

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

fn audience() -> ConsentStateAudience {
    ConsentStateAudience {
        environment: "production".to_owned(),
        callback_host: "console.example.invalid".to_owned(),
    }
}

fn session() -> CallbackSession {
    CallbackSession {
        tenant_account_id: TENANT.to_owned(),
        principal_id: PRINCIPAL.to_owned(),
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

fn begin_command(callback: attempts_v1::CallbackBinding) -> attempts_v1::BeginAuthorization {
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
        callback: callback.into(),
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

#[derive(Clone)]
struct FixedRoutes;

impl CallbackExchangeRoutes for FixedRoutes {
    type Error = TestError;

    async fn exchange_origin(
        &self,
        _attempt: &AuthorizationAttempt,
        response_client_id: Option<&str>,
    ) -> Result<Option<attempts_v1::ExchangeOrigin>, Self::Error> {
        if response_client_id.is_some_and(|id| id != "registered") {
            return Ok(None);
        }
        Ok(Some(attempts_v1::ExchangeOrigin {
            host: "issuer.example.invalid".to_owned(),
            port: 443,
        }))
    }
}

type PlaintextLog = Arc<Mutex<Vec<(Vec<u8>, Vec<u8>)>>>;

#[derive(Clone)]
struct RecordingExchanger {
    store: AuthorizationAttemptStore,
    calls: Arc<Mutex<Vec<exchange_v1::ExchangeAuthorizationCodeRequest>>>,
    phases: Arc<Mutex<Vec<Option<attempts_v1::AuthorizationAttemptPhase>>>>,
    plaintext: PlaintextLog,
    recipient: XKey,
    sender_public: XKey,
}

impl AuthorizationCodeExchanger for RecordingExchanger {
    type Error = TestError;

    async fn exchange(
        &self,
        request: exchange_v1::ExchangeAuthorizationCodeRequest,
    ) -> Result<exchange_v1::ExchangeAuthorizationCodeResponse, Self::Error> {
        let code = self
            .recipient
            .open(&request.xkey_sealed_code, &self.sender_public)
            .map_err(|_| TestError)?;
        let state = self
            .recipient
            .open(&request.xkey_sealed_state, &self.sender_public)
            .map_err(|_| TestError)?;
        self.plaintext.lock().expect("plaintext").push((code, state));
        self.calls.lock().expect("calls").push(request);
        let phase = self
            .store
            .load_attempt(&parent(), ATTEMPT_ID)
            .await
            .ok()
            .and_then(|(state, _)| state.phase());
        self.phases.lock().expect("phases").push(phase);
        Ok(staged_response())
    }
}

struct Fixture {
    _server: JetStreamTestServer,
    store: AuthorizationAttemptStore,
    signer: Ed25519StateSigner,
    bindings: HmacCallbackBindings,
    cookie: BrowserCookie,
    calls: Arc<Mutex<Vec<exchange_v1::ExchangeAuthorizationCodeRequest>>>,
    phases: Arc<Mutex<Vec<Option<attempts_v1::AuthorizationAttemptPhase>>>>,
    plaintext: PlaintextLog,
    recipient: XKey,
}

async fn fixture() -> Fixture {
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
    let signer = Ed25519StateSigner::new(StateSigningKey::from_seed(1, [11; 32]).expect("signing key"));
    let bindings = HmacCallbackBindings::new(
        BrowserBindingKey::from_bytes([12; 32]),
        InitiatorBindingKeys::new(1, [13; 32]).expect("binding keys"),
    );
    let cookie = BrowserCookie::generate().expect("cookie");
    let recipient = XKey::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let phases = Arc::new(Mutex::new(Vec::new()));
    let plaintext = Arc::new(Mutex::new(Vec::new()));
    Fixture {
        _server: server,
        store,
        signer,
        bindings,
        cookie,
        calls,
        phases,
        plaintext,
        recipient,
    }
}

impl Fixture {
    fn callback_binding(&self, attempt_id: &types::AuthorizationAttemptId) -> attempts_v1::CallbackBinding {
        attempts_v1::CallbackBinding {
            state_nonce_id: attempts_v1::StateNonceId {
                value: "nonce".to_owned(),
            }
            .into(),
            state_signing_version: attempts_v1::StateSigningKeyVersion { value: 1 }.into(),
            browser_binding_digest: self.bindings.browser_key().digest(self.cookie.value()).into(),
            initiator_binding: self
                .bindings
                .initiator_keys()
                .current_binding(&session(), attempt_id)
                .expect("initiator")
                .into(),
        }
    }

    async fn begin(&self, attempt_id: &str) {
        let command = begin_command(self.callback_binding(&types::AuthorizationAttemptId {
            value: attempt_id.to_owned(),
        }));
        let mut command = command;
        command.attempt_id = types::AuthorizationAttemptId {
            value: attempt_id.to_owned(),
        }
        .into();
        self.store
            .begin(
                CommandId::from_str("00000000-0000-4000-8000-000000000010").expect("command id"),
                &BeginAuthorization::try_from(command).expect("valid command"),
            )
            .await
            .expect("begin");
    }

    async fn state(&self, attempt_id: &str) -> String {
        self.signer
            .sign_state(ConsentStateClaims {
                attempt_id: types::AuthorizationAttemptId {
                    value: attempt_id.to_owned(),
                },
                nonce_id: attempts_v1::StateNonceId {
                    value: "nonce".to_owned(),
                },
                audience: audience(),
                expires_at: buffa_types::google::protobuf::Timestamp {
                    seconds: 2_000_000_000,
                    nanos: 0,
                    ..Default::default()
                },
                signing_key_version: attempts_v1::StateSigningKeyVersion { value: 1 },
            })
            .await
            .expect("state")
    }

    fn query(&self, state: &str) -> String {
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("state", state)
            .append_pair("code", "authorization-code")
            .append_pair("iss", "https://issuer.example.invalid")
            .finish()
    }

    fn cookie_header(&self) -> String {
        format!("other=1; {}", self.cookie.set_cookie(600))
    }
}

fn build_service(
    fixture: &Fixture,
) -> CallbackService<
    AuthorizationAttemptStore,
    RotatingStateVerifier,
    HmacCallbackBindings,
    FixedRoutes,
    XkeyCallbackSealer<StaticXkeyRegistration>,
    GuardedAuthorizationCodeExchanger<AuthorizationAttemptStore, RecordingExchanger>,
> {
    let mut keyring = StateKeyring::new();
    keyring.insert(fixture.signer.verifying_key()).expect("keyring");
    let verifier = RotatingStateVerifier::new(keyring, audience()).with_clock(|| 1_000);
    let sender = XKey::new();
    let recipient = fixture.recipient.clone();
    let sealer = XkeyCallbackSealer::new(
        ConnectionsServiceXkey::from_seed(&sender.seed().expect("seed")).expect("sender"),
        SecretsServiceXkey::from_public_key(&recipient.public_key()).expect("recipient"),
        StaticXkeyRegistration::new([sender.public_key()]),
    );
    let recording = RecordingExchanger {
        store: fixture.store.clone(),
        calls: fixture.calls.clone(),
        phases: fixture.phases.clone(),
        plaintext: fixture.plaintext.clone(),
        recipient,
        sender_public: XKey::from_public_key(&sender.public_key()).expect("sender public"),
    };
    let guarded = GuardedAuthorizationCodeExchanger::new(fixture.store.clone(), parent(), recording);
    CallbackService::new(
        parent(),
        fixture.store.clone(),
        verifier,
        fixture.bindings.clone(),
        FixedRoutes,
        sealer,
        guarded,
    )
    .with_clock(|| 1_000)
}

fn ingress(
    fixture: &Fixture,
) -> CallbackIngress<SingleTenantStateAuthority<RotatingStateVerifier>, StaticAttemptProjectDirectory> {
    ingress_with_continuation(fixture, None)
}

fn ingress_with_continuation(
    fixture: &Fixture,
    continuation: Option<Arc<dyn StagedCallbackContinuation>>,
) -> CallbackIngress<SingleTenantStateAuthority<RotatingStateVerifier>, StaticAttemptProjectDirectory> {
    let mut keyring = StateKeyring::new();
    keyring.insert(fixture.signer.verifying_key()).expect("keyring");
    let verifier = SingleTenantStateAuthority::new(
        TENANT,
        RotatingStateVerifier::new(keyring, audience()).with_clock(|| 1_000),
    );
    let mut directory = StaticAttemptProjectDirectory::new();
    directory.insert(TENANT, ATTEMPT_ID, parent()).expect("directory");
    directory.insert(TENANT, "attempt-2", parent()).expect("directory");
    let mut services = CallbackServicePool::new();
    services.insert(build_service(fixture)).expect("service");
    if let Some(continuation) = continuation {
        services = services
            .with_continuation(&parent(), continuation)
            .expect("continuation");
    }
    CallbackIngress::new(verifier, directory, services)
}

#[derive(Default)]
struct RecordingContinuation(Mutex<Vec<(VerifiedGatewaySession, PostExchangeRequest)>>);

impl StagedCallbackContinuation for RecordingContinuation {
    fn continue_staged<'a>(
        &'a self,
        session: &'a VerifiedGatewaySession,
        request: PostExchangeRequest,
    ) -> BoxFuture<'a, Result<(), CallbackError>> {
        self.0.lock().unwrap().push((session.clone(), request));
        Box::pin(async { Ok(()) })
    }
}

struct FailingContinuation;

impl StagedCallbackContinuation for FailingContinuation {
    fn continue_staged<'a>(
        &'a self,
        _session: &'a VerifiedGatewaySession,
        _request: PostExchangeRequest,
    ) -> BoxFuture<'a, Result<(), CallbackError>> {
        Box::pin(async { Err(CallbackError::Unavailable("continuation unavailable".into())) })
    }
}

#[tokio::test]
async fn staged_callback_continues_once_with_the_verified_principal() {
    let fixture = fixture().await;
    fixture.begin(ATTEMPT_ID).await;
    let state = fixture.state(ATTEMPT_ID).await;
    let continuation = Arc::new(RecordingContinuation::default());
    let ingress = ingress_with_continuation(&fixture, Some(continuation.clone()));
    let request_for = |principal| {
        GatewayCallbackRequest::new(
            fixture.query(&state),
            Some(fixture.cookie_header()),
            Some(VerifiedGatewaySession::from_verified_session(TENANT, principal).unwrap()),
        )
    };
    assert_eq!(
        ingress.handle(request_for("different-person")).await.unwrap(),
        CallbackIngressReply::Neutral
    );
    assert!(continuation.0.lock().unwrap().is_empty());
    let reply = ingress.handle(request_for(PRINCIPAL)).await.unwrap();
    let CallbackIngressReply::Claimed(claimed) = reply else {
        panic!("callback did not stage");
    };
    assert_eq!(
        ingress.handle(request_for(PRINCIPAL)).await.unwrap(),
        CallbackIngressReply::Neutral
    );
    let calls = continuation.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0.tenant_account_id(), TENANT);
    assert_eq!(calls[0].0.principal_id(), PRINCIPAL);
    assert_eq!(&calls[0].1, &PostExchangeRequest::from_claimed(&claimed).unwrap());
}

#[tokio::test]
async fn continuation_failure_preserves_the_durable_claim_reply() {
    let fixture = fixture().await;
    fixture.begin(ATTEMPT_ID).await;
    let state = fixture.state(ATTEMPT_ID).await;
    let ingress = ingress_with_continuation(&fixture, Some(Arc::new(FailingContinuation)));
    let request = || {
        GatewayCallbackRequest::new(
            fixture.query(&state),
            Some(fixture.cookie_header()),
            Some(VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).unwrap()),
        )
    };

    assert!(matches!(
        ingress.handle(request()).await.unwrap(),
        CallbackIngressReply::Claimed(_)
    ));
    assert_eq!(ingress.handle(request()).await.unwrap(), CallbackIngressReply::Neutral);
}

#[tokio::test]
async fn claimed_callback_seals_and_dispatches_after_the_write_ahead_commit() {
    let fixture = fixture().await;
    fixture.begin(ATTEMPT_ID).await;
    let state = fixture.state(ATTEMPT_ID).await;
    let ingress = ingress(&fixture);

    let reply = ingress
        .handle(GatewayCallbackRequest::new(
            fixture.query(&state),
            Some(fixture.cookie_header()),
            Some(VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session")),
        ))
        .await
        .expect("ingress");

    let CallbackIngressReply::Claimed(claimed) = reply else {
        panic!("expected claimed callback");
    };
    assert_eq!(claimed.attempt_id.value, ATTEMPT_ID);
    assert_eq!(claimed.connection_id.value, CONNECTION_ID);
    assert!(matches!(
        claimed.outcome,
        trogon_connector_control::authorization_attempts::CallbackOutcome::ExchangeStaged { .. }
    ));
    assert_eq!(
        fixture.phases.lock().expect("phases").as_slice(),
        &[Some(attempts_v1::AuthorizationAttemptPhase::Exchanging)],
        "StartCodeExchange must commit before the exchange"
    );
    let plaintext = fixture.plaintext.lock().expect("plaintext");
    assert_eq!(plaintext.len(), 1);
    assert_eq!(plaintext[0].0, b"authorization-code");
    assert_eq!(plaintext[0].1, state.as_bytes());
}

#[tokio::test]
async fn wrong_session_is_neutral_and_does_not_consume_the_attempt() {
    let fixture = fixture().await;
    fixture.begin(ATTEMPT_ID).await;
    let state = fixture.state(ATTEMPT_ID).await;
    let ingress = ingress(&fixture);
    let query = fixture.query(&state);
    let cookie = fixture.cookie_header();

    let wrong = ingress
        .handle(GatewayCallbackRequest::new(
            query.clone(),
            Some(cookie.clone()),
            Some(VerifiedGatewaySession::from_verified_session(TENANT, "someone-else").expect("session")),
        ))
        .await
        .expect("wrong session");
    assert_eq!(wrong, CallbackIngressReply::Neutral);
    assert!(fixture.calls.lock().expect("calls").is_empty());
    assert_eq!(
        fixture.store.load(ATTEMPT_ID).await.expect("load").0.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
    );

    let claimed = ingress
        .handle(GatewayCallbackRequest::new(
            query.clone(),
            Some(cookie.clone()),
            Some(VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session")),
        ))
        .await
        .expect("right session");
    assert!(matches!(claimed, CallbackIngressReply::Claimed(_)));

    let replay = ingress
        .handle(GatewayCallbackRequest::new(
            query,
            Some(cookie),
            Some(VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session")),
        ))
        .await
        .expect("replay");
    assert_eq!(replay, CallbackIngressReply::Neutral);
    assert_eq!(fixture.calls.lock().expect("calls").len(), 1);
}

#[tokio::test]
async fn anonymous_missing_cookie_and_malformed_queries_are_neutral_without_dispatch() {
    let fixture = fixture().await;
    fixture.begin(ATTEMPT_ID).await;
    let state = fixture.state(ATTEMPT_ID).await;
    let ingress = ingress(&fixture);
    let query = fixture.query(&state);
    let cookie = fixture.cookie_header();
    let session = VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session");

    assert_eq!(
        ingress
            .handle(GatewayCallbackRequest::new(query.clone(), Some(cookie.clone()), None))
            .await
            .expect("anonymous"),
        CallbackIngressReply::Neutral
    );
    assert_eq!(
        ingress
            .handle(GatewayCallbackRequest::new(query.clone(), None, Some(session.clone())))
            .await
            .expect("cookie"),
        CallbackIngressReply::Neutral
    );
    assert_eq!(
        ingress
            .handle(GatewayCallbackRequest::new(
                format!("{query}&tenant=other"),
                Some(cookie),
                Some(session),
            ))
            .await
            .expect("query"),
        CallbackIngressReply::Neutral
    );
    assert!(fixture.calls.lock().expect("calls").is_empty());
}

#[tokio::test]
async fn revoked_state_keys_are_neutral_at_the_ingress() {
    let fixture = fixture().await;
    fixture.begin(ATTEMPT_ID).await;
    let state = fixture.state(ATTEMPT_ID).await;
    let mut keyring = StateKeyring::new();
    keyring.insert(fixture.signer.verifying_key()).expect("keyring");
    keyring.revoke(1);
    let verifier = SingleTenantStateAuthority::new(
        TENANT,
        RotatingStateVerifier::new(keyring, audience()).with_clock(|| 1_000),
    );
    let mut directory = StaticAttemptProjectDirectory::new();
    directory.insert(TENANT, ATTEMPT_ID, parent()).expect("directory");
    let mut services = CallbackServicePool::new();
    services.insert(build_service(&fixture)).expect("service");
    let ingress = CallbackIngress::new(verifier, directory, services);

    let reply = ingress
        .handle(GatewayCallbackRequest::new(
            fixture.query(&state),
            Some(fixture.cookie_header()),
            Some(VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session")),
        ))
        .await
        .expect("revoked");

    assert_eq!(reply, CallbackIngressReply::Neutral);
    assert!(fixture.calls.lock().expect("calls").is_empty());
}

#[tokio::test]
async fn returned_client_id_is_checked_before_consuming_the_callback() {
    let fixture = fixture().await;
    fixture.begin(ATTEMPT_ID).await;
    let state = fixture.state(ATTEMPT_ID).await;
    let ingress = ingress(&fixture);
    let delivery = |suffix: &str| {
        GatewayCallbackRequest::new(
            format!("{}&client_id={suffix}", fixture.query(&state)),
            Some(fixture.cookie_header()),
            Some(VerifiedGatewaySession::from_verified_session(TENANT, PRINCIPAL).expect("session")),
        )
    };
    for invalid in [
        "",
        "other",
        "registered&client%5fid=registered",
        "registered%00",
        "dynamic_agent_client",
    ] {
        assert_eq!(
            ingress.handle(delivery(invalid)).await.expect("callback"),
            CallbackIngressReply::Neutral
        );
    }
    assert!(fixture.calls.lock().expect("calls").is_empty());
    assert_eq!(
        fixture.store.load(ATTEMPT_ID).await.expect("load").0.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
    );
    let accepted = ingress.handle(delivery("registered")).await.expect("registered");
    assert!(matches!(accepted, CallbackIngressReply::Claimed(_)));
    assert_eq!(fixture.calls.lock().expect("calls").len(), 1);
    assert_eq!(
        ingress.handle(delivery("registered")).await.expect("replay"),
        CallbackIngressReply::Neutral
    );
    assert_eq!(fixture.calls.lock().expect("calls").len(), 1);
}
