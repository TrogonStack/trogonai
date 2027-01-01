#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::str::FromStr as _;
use std::sync::{Arc, Mutex};

use async_nats::jetstream::{self, kv};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{TokenBundle, TokenEndpointError};
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

use trogon_connector_control::authorization_attempts::{
    AttemptTransition, AuthorizationAttemptStore, AuthorizationCodeExchanger, BeginAuthorization, CallbackBindings,
    CallbackExchangeRoutes, CallbackOutcome, CallbackReply, CallbackRequest, CallbackService, CallbackSession,
    CallbackStateVerifier, RecoveryOutcome, SealedCallbackMaterial, VerifiedCallbackState,
};

const ATTEMPT_ID: &str = "attempt";
const CONNECTION_ID: &str = "connection";

#[derive(Debug, thiserror::Error)]
#[error("test port failure")]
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

fn owner() -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: parent().project_id,
        }))),
    }
}

fn target() -> attempts_v1::AuthorizationTarget {
    attempts_v1::AuthorizationTarget {
        connection_id: types::ConnectionId {
            value: CONNECTION_ID.to_owned(),
        }
        .into(),
        owner: owner().into(),
        connector_release: release().into(),
        provider_app: app().into(),
        reconnect: None.into(),
        resource_parent: parent().into(),
        own_grant: None.into(),
    }
}

fn request() -> attempts_v1::AuthorizationRequest {
    attempts_v1::AuthorizationRequest {
        authority: attempts_v1::RequestedAuthority {
            required_scopes: vec![types::ProviderScope {
                value: "read".to_owned(),
            }],
            optional_scopes: vec![types::ProviderScope {
                value: "write".to_owned(),
            }],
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

fn capsule_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn expiry() -> buffa_types::google::protobuf::Timestamp {
    buffa_types::google::protobuf::Timestamp {
        seconds: 2_000_000_000,
        nanos: 0,
        ..Default::default()
    }
}

fn begin_command() -> attempts_v1::BeginAuthorization {
    attempts_v1::BeginAuthorization {
        attempt_id: types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        }
        .into(),
        target: target().into(),
        request: request().into(),
        callback: callback_binding().into(),
        capsule_ref: capsule_ref().into(),
        expires_at: expiry().into(),
        resource_parent: parent().into(),
    }
}

fn verified_state() -> VerifiedCallbackState {
    VerifiedCallbackState {
        attempt_id: types::AuthorizationAttemptId {
            value: ATTEMPT_ID.to_owned(),
        },
        state_nonce_id: attempts_v1::StateNonceId {
            value: "nonce".to_owned(),
        },
        state_signing_version: attempts_v1::StateSigningKeyVersion { value: 1 },
    }
}

fn callback_request() -> CallbackRequest {
    CallbackRequest {
        delivery_id: "delivery-1".to_owned(),
        state: "signed-state".to_owned(),
        code: Some("authorization-code".to_owned()),
        provider_error: None,
        response_client_id: None,
        response_issuer: Some("https://issuer.example.invalid".to_owned()),
        browser_cookie: Some("browser-cookie".to_owned()),
        session: CallbackSession {
            tenant_account_id: "tenant".to_owned(),
            principal_id: "person".to_owned(),
        },
    }
}

fn claim_transition() -> AttemptTransition {
    AttemptTransition::try_from(attempts_v1::ClaimOAuthCallback {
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
    })
    .expect("valid command")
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

#[derive(Clone)]
struct TestStateVerifier {
    verified: Option<VerifiedCallbackState>,
}

impl CallbackStateVerifier for TestStateVerifier {
    type Error = TestError;

    async fn verify(&self, _state: &str) -> Result<Option<VerifiedCallbackState>, Self::Error> {
        Ok(self.verified.clone())
    }
}

#[derive(Clone)]
struct TestBindings {
    browser: Option<attempts_v1::BrowserBindingDigest>,
    initiator: Option<attempts_v1::SessionInitiatorBinding>,
    key_versions: Arc<Mutex<Vec<u32>>>,
    browser_barrier: Option<Arc<tokio::sync::Barrier>>,
}

impl CallbackBindings for TestBindings {
    type Error = TestError;

    async fn browser_digest(
        &self,
        _cookie_value: &str,
    ) -> Result<Option<attempts_v1::BrowserBindingDigest>, Self::Error> {
        if let Some(barrier) = &self.browser_barrier {
            barrier.wait().await;
        }
        Ok(self.browser.clone())
    }

    async fn initiator_binding(
        &self,
        key_version: u32,
        _session: &CallbackSession,
        _attempt_id: &types::AuthorizationAttemptId,
    ) -> Result<Option<attempts_v1::SessionInitiatorBinding>, Self::Error> {
        self.key_versions.lock().expect("key versions").push(key_version);
        Ok(self.initiator.clone())
    }
}

#[derive(Clone)]
struct TestRoutes {
    requests: Arc<Mutex<usize>>,
    origin: Option<attempts_v1::ExchangeOrigin>,
}

impl CallbackExchangeRoutes for TestRoutes {
    type Error = TestError;

    async fn exchange_origin(
        &self,
        _attempt: &trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt,
        response_client_id: Option<&str>,
    ) -> Result<Option<attempts_v1::ExchangeOrigin>, Self::Error> {
        *self.requests.lock().expect("route requests") += 1;
        Ok(self.origin.clone().filter(|_| response_client_id.is_none()))
    }
}

#[derive(Clone)]
struct TestSealer {
    fail: bool,
    calls: Arc<Mutex<usize>>,
}

impl trogon_connector_control::authorization_attempts::CallbackSealer for TestSealer {
    type Error = TestError;

    async fn seal(&self, _code: &str, _state: &str) -> Result<SealedCallbackMaterial, Self::Error> {
        *self.calls.lock().expect("sealer calls") += 1;
        if self.fail {
            return Err(TestError);
        }
        Ok(SealedCallbackMaterial {
            xkey_sealed_code: b"sealed-code".to_vec(),
            xkey_sealed_state: b"sealed-state".to_vec(),
        })
    }
}

#[derive(Clone)]
struct RecordingExchanger {
    route_requests: Arc<Mutex<usize>>,
    store: AuthorizationAttemptStore,
    calls: Arc<Mutex<Vec<exchange_v1::ExchangeAuthorizationCodeRequest>>>,
    phases: Arc<Mutex<Vec<Option<attempts_v1::AuthorizationAttemptPhase>>>>,
    response: Arc<dyn Fn() -> Result<exchange_v1::ExchangeAuthorizationCodeResponse, TestError> + Send + Sync>,
}

impl RecordingExchanger {
    fn new(
        store: AuthorizationAttemptStore,
        response: impl Fn() -> Result<exchange_v1::ExchangeAuthorizationCodeResponse, TestError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            route_requests: Arc::default(),
            store,
            calls: Arc::new(Mutex::new(Vec::new())),
            phases: Arc::new(Mutex::new(Vec::new())),
            response: Arc::new(response),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.lock().expect("calls").len()
    }
}

impl AuthorizationCodeExchanger for RecordingExchanger {
    type Error = TestError;

    async fn exchange(
        &self,
        request: exchange_v1::ExchangeAuthorizationCodeRequest,
    ) -> Result<exchange_v1::ExchangeAuthorizationCodeResponse, Self::Error> {
        self.calls.lock().expect("calls").push(request);
        let phase = self
            .store
            .load(ATTEMPT_ID)
            .await
            .ok()
            .and_then(|(state, _)| state.phase());
        self.phases.lock().expect("phases").push(phase);
        (self.response)()
    }
}

type TestService = CallbackService<
    AuthorizationAttemptStore,
    TestStateVerifier,
    TestBindings,
    TestRoutes,
    TestSealer,
    RecordingExchanger,
>;
type SealerCalls = Arc<Mutex<usize>>;
type KeyVersions = Arc<Mutex<Vec<u32>>>;
type TestServiceParts = (TestService, SealerCalls, KeyVersions);

fn test_service(
    store: AuthorizationAttemptStore,
    verified: Option<VerifiedCallbackState>,
    browser: Option<attempts_v1::BrowserBindingDigest>,
    initiator: Option<attempts_v1::SessionInitiatorBinding>,
    origin: Option<attempts_v1::ExchangeOrigin>,
    sealer_fail: bool,
    exchanger: RecordingExchanger,
) -> TestServiceParts {
    let sealer_calls = Arc::new(Mutex::new(0));
    let key_versions = Arc::new(Mutex::new(Vec::new()));
    let service = CallbackService::new(
        parent(),
        store,
        TestStateVerifier { verified },
        TestBindings {
            browser,
            initiator,
            key_versions: key_versions.clone(),
            browser_barrier: None,
        },
        TestRoutes {
            origin,
            requests: exchanger.route_requests.clone(),
        },
        TestSealer {
            fail: sealer_fail,
            calls: sealer_calls.clone(),
        },
        exchanger,
    )
    .with_clock(|| 1_000);
    (service, sealer_calls, key_versions)
}

fn matching_bindings() -> (
    Option<attempts_v1::BrowserBindingDigest>,
    Option<attempts_v1::SessionInitiatorBinding>,
) {
    (
        Some(attempts_v1::BrowserBindingDigest { value: vec![7; 32] }),
        Some(attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }),
    )
}

fn exchange_origin() -> Option<attempts_v1::ExchangeOrigin> {
    Some(attempts_v1::ExchangeOrigin {
        host: "issuer.example.invalid".to_owned(),
        port: 443,
    })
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

fn exchange_failed(
    reason: exchange_v1::ExchangeFailureReason,
    provider_error: Option<TokenEndpointError>,
) -> exchange_v1::ExchangeAuthorizationCodeResponse {
    exchange_v1::ExchangeAuthorizationCodeResponse {
        result: exchange_v1::__buffa::oneof::exchange_authorization_code_response::Result::Failed(Box::new(
            exchange_v1::ExchangeFailure {
                reason: reason.into(),
                provider_error: provider_error.map(Into::into),
                retry_after: None.into(),
            },
        ))
        .into(),
    }
}

#[tokio::test]
async fn concurrent_replays_of_the_same_delivery_send_one_exchange() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();
    let service = CallbackService::new(
        parent(),
        store,
        TestStateVerifier {
            verified: Some(verified_state()),
        },
        TestBindings {
            browser,
            initiator,
            key_versions: Arc::default(),
            browser_barrier: Some(Arc::new(tokio::sync::Barrier::new(2))),
        },
        TestRoutes {
            requests: exchanger.route_requests.clone(),
            origin: exchange_origin(),
        },
        TestSealer {
            fail: false,
            calls: Arc::default(),
        },
        exchanger.clone(),
    )
    .with_clock(|| 1_000);

    let (first, second) = tokio::join!(service.handle(callback_request()), service.handle(callback_request()));

    assert_eq!(exchanger.call_count(), 1);
    assert!(matches!(
        (first.expect("first callback"), second.expect("second callback")),
        (CallbackReply::Claimed(_), CallbackReply::Neutral) | (CallbackReply::Neutral, CallbackReply::Claimed(_))
    ));
}

#[tokio::test]
async fn callback_claims_then_writes_exchange_before_sending_once() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();
    let (service, sealer_calls, key_versions) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger.clone(),
    );

    let reply = service.handle(callback_request()).await.expect("callback");
    let CallbackReply::Claimed(claimed) = reply else {
        panic!("expected a claimed callback");
    };
    assert_eq!(claimed.attempt_id.value, ATTEMPT_ID);
    assert_eq!(claimed.connection_id.value, CONNECTION_ID);
    let CallbackOutcome::ExchangeStaged { staged_bundle_ref } = claimed.outcome else {
        panic!("expected a staged exchange");
    };
    assert_eq!(staged_bundle_ref.version, 1);

    let (state, _) = store.load(ATTEMPT_ID).await.expect("load");
    assert_eq!(state.phase(), Some(attempts_v1::AuthorizationAttemptPhase::Exchanging));
    assert_eq!(*sealer_calls.lock().expect("sealer calls"), 1);
    assert_eq!(key_versions.lock().expect("key versions").as_slice(), &[1]);

    let calls = exchanger.calls.lock().expect("calls");
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    let attempt_ref = call.attempt_ref.as_option().expect("attempt ref");
    assert_eq!(
        attempt_ref.attempt_id.as_option().expect("attempt id").value,
        ATTEMPT_ID
    );
    assert_eq!(attempt_ref.resource_parent.as_option(), Some(&parent()));
    assert_eq!(call.capsule_ref.as_option(), Some(&capsule_ref()));
    assert_eq!(call.provider_app.as_option(), Some(&app()));
    assert_eq!(call.connector_release.as_option(), Some(&release()));
    assert_eq!(call.redirect_uri, "https://console.example.invalid/oauth/callback");
    assert_eq!(call.xkey_sealed_code, b"sealed-code");
    assert_eq!(call.xkey_sealed_state, b"sealed-state");
    assert_eq!(
        exchanger.phases.lock().expect("phases").as_slice(),
        &[Some(attempts_v1::AuthorizationAttemptPhase::Exchanging)],
        "StartCodeExchange must be durable before the broker is called"
    );
}

#[tokio::test]
async fn unknown_state_and_replays_are_neutral_and_never_resend() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();

    let (unknown_service, _, _) = test_service(
        store.clone(),
        None,
        browser.clone(),
        initiator.clone(),
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    assert_eq!(
        unknown_service.handle(callback_request()).await.expect("unknown"),
        CallbackReply::Neutral
    );
    assert_eq!(exchanger.call_count(), 0);

    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    assert!(matches!(
        service.handle(callback_request()).await.expect("first"),
        CallbackReply::Claimed(_)
    ));
    assert_eq!(exchanger.call_count(), 1);

    let mut replay = callback_request();
    replay.delivery_id = "delivery-2".to_owned();
    assert_eq!(service.handle(replay).await.expect("replay"), CallbackReply::Neutral);
    assert_eq!(
        service.handle(callback_request()).await.expect("same delivery replay"),
        CallbackReply::Neutral
    );
    assert_eq!(exchanger.call_count(), 1);
}

#[tokio::test]
async fn wrong_browser_cookie_session_and_issuer_are_neutral() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));

    let (wrong_cookie, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        Some(attempts_v1::BrowserBindingDigest { value: vec![1; 32] }),
        Some(attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }),
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    assert_eq!(
        wrong_cookie.handle(callback_request()).await.expect("cookie"),
        CallbackReply::Neutral
    );

    let (wrong_session, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        Some(attempts_v1::BrowserBindingDigest { value: vec![7; 32] }),
        Some(attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![2; 32],
        }),
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    assert_eq!(
        wrong_session.handle(callback_request()).await.expect("session"),
        CallbackReply::Neutral
    );

    let (missing_cookie, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        Some(attempts_v1::BrowserBindingDigest { value: vec![7; 32] }),
        Some(attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }),
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    let mut request = callback_request();
    request.browser_cookie = None;
    assert_eq!(
        missing_cookie.handle(request).await.expect("missing cookie"),
        CallbackReply::Neutral
    );

    let (issuer_service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        Some(attempts_v1::BrowserBindingDigest { value: vec![7; 32] }),
        Some(attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }),
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    let mut wrong_issuer = callback_request();
    wrong_issuer.response_issuer = Some("https://attacker.example.invalid".to_owned());
    assert_eq!(
        issuer_service.handle(wrong_issuer).await.expect("issuer"),
        CallbackReply::Neutral
    );

    let mut wrong_nonce = verified_state();
    wrong_nonce.state_nonce_id.value = "other-nonce".to_owned();
    let (nonce_service, _, _) = test_service(
        store.clone(),
        Some(wrong_nonce),
        Some(attempts_v1::BrowserBindingDigest { value: vec![7; 32] }),
        Some(attempts_v1::SessionInitiatorBinding {
            key_version: 1,
            digest: vec![8; 32],
        }),
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    assert_eq!(
        nonce_service.handle(callback_request()).await.expect("nonce"),
        CallbackReply::Neutral
    );

    let (state, _) = store.load(ATTEMPT_ID).await.expect("load");
    assert_eq!(
        state.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
    );
    assert_eq!(*exchanger.route_requests.lock().expect("route requests"), 0);
    assert_eq!(exchanger.call_count(), 0);
}

#[tokio::test]
async fn a_replay_against_a_claimed_attempt_is_neutral_and_does_not_send() {
    let (_server, store) = fixture().await;
    let revision = begin(&store).await;
    let claim_id = CommandId::from_str("00000000-0000-4000-8000-000000000002").expect("claim id");
    store
        .transition(claim_id, &claim_transition(), revision)
        .await
        .expect("claim");

    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();
    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger.clone(),
    );

    assert_eq!(
        service.handle(callback_request()).await.expect("replay"),
        CallbackReply::Neutral
    );
    assert_eq!(exchanger.call_count(), 0);
    let (state, _) = store.load(ATTEMPT_ID).await.expect("load");
    assert_eq!(
        state.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::CallbackClaimed)
    );
}

#[tokio::test]
async fn provider_error_is_claimed_then_failed_without_exchange() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();
    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    let mut request = callback_request();
    request.code = None;
    request.provider_error = Some("access_denied".to_owned());

    let reply = service.handle(request).await.expect("callback");
    let CallbackReply::Claimed(claimed) = reply else {
        panic!("expected a claimed callback");
    };
    assert_eq!(
        claimed.outcome,
        CallbackOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::ProviderAuthorizationError,
            provider_error: Some(attempts_v1::ProviderOauthError::AccessDenied),
        }
    );
    let (state, _) = store.load(ATTEMPT_ID).await.expect("load");
    assert_eq!(state.phase(), Some(attempts_v1::AuthorizationAttemptPhase::Failed));
    assert_eq!(exchanger.call_count(), 0);
}

#[tokio::test]
async fn missing_code_fails_the_claimed_attempt_without_exchange() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();
    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    let mut request = callback_request();
    request.code = None;

    let reply = service.handle(request).await.expect("callback");
    let CallbackReply::Claimed(claimed) = reply else {
        panic!("expected a claimed callback");
    };
    assert_eq!(
        claimed.outcome,
        CallbackOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::ExchangeInputLost,
            provider_error: None,
        }
    );
    assert_eq!(exchanger.call_count(), 0);
}

#[tokio::test]
async fn unknown_exchange_outcomes_are_marked_without_replay() {
    for response in [
        exchange_failed(exchange_v1::ExchangeFailureReason::OutcomeUnknown, None),
        exchange_failed(exchange_v1::ExchangeFailureReason::Denied, None),
    ] {
        let (_server, store) = fixture().await;
        begin(&store).await;
        let exchanger = RecordingExchanger::new(store.clone(), move || Ok(response.clone()));
        let (browser, initiator) = matching_bindings();
        let (service, _, _) = test_service(
            store.clone(),
            Some(verified_state()),
            browser,
            initiator,
            exchange_origin(),
            false,
            exchanger.clone(),
        );

        let reply = service.handle(callback_request()).await.expect("callback");
        let CallbackReply::Claimed(claimed) = reply else {
            panic!("expected a claimed callback");
        };
        assert_eq!(claimed.outcome, CallbackOutcome::OutcomeUnknown);
        let (state, _) = store.load(ATTEMPT_ID).await.expect("load");
        assert_eq!(
            state.phase(),
            Some(attempts_v1::AuthorizationAttemptPhase::OutcomeUnknown)
        );
        assert_eq!(exchanger.call_count(), 1);

        let mut replay = callback_request();
        replay.delivery_id = "delivery-2".to_owned();
        assert_eq!(service.handle(replay).await.expect("replay"), CallbackReply::Neutral);
        assert_eq!(exchanger.call_count(), 1);
    }
}

#[tokio::test]
async fn exchange_transport_failure_marks_unknown_without_retry() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Err(TestError));
    let (browser, initiator) = matching_bindings();
    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger.clone(),
    );

    let reply = service.handle(callback_request()).await.expect("callback");
    let CallbackReply::Claimed(claimed) = reply else {
        panic!("expected a claimed callback");
    };
    assert_eq!(claimed.outcome, CallbackOutcome::OutcomeUnknown);
    let (state, _) = store.load(ATTEMPT_ID).await.expect("load");
    assert_eq!(
        state.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::OutcomeUnknown)
    );
    assert_eq!(exchanger.call_count(), 1);
}

#[tokio::test]
async fn sealer_failure_fails_without_sending() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();
    let (service, sealer_calls, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        true,
        exchanger.clone(),
    );

    let reply = service.handle(callback_request()).await.expect("callback");
    let CallbackReply::Claimed(claimed) = reply else {
        panic!("expected a claimed callback");
    };
    assert_eq!(
        claimed.outcome,
        CallbackOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::ExchangeInputLost,
            provider_error: None,
        }
    );
    assert_eq!(*sealer_calls.lock().expect("sealer calls"), 1);
    assert_eq!(exchanger.call_count(), 0);
}

#[tokio::test]
async fn exchange_failures_map_to_terminal_or_unknown_outcomes() {
    let rejected = exchange_failed(
        exchange_v1::ExchangeFailureReason::ProviderRejected,
        Some(TokenEndpointError::InvalidGrant),
    );
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), move || Ok(rejected.clone()));
    let (browser, initiator) = matching_bindings();
    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger,
    );
    let reply = service.handle(callback_request()).await.expect("callback");
    let CallbackReply::Claimed(claimed) = reply else {
        panic!("expected a claimed callback");
    };
    assert_eq!(
        claimed.outcome,
        CallbackOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::ProviderExchangeRejected,
            provider_error: Some(attempts_v1::ProviderOauthError::InvalidGrant),
        }
    );

    let capsule_unavailable = exchange_failed(exchange_v1::ExchangeFailureReason::CapsuleUnavailable, None);
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), move || Ok(capsule_unavailable.clone()));
    let (browser, initiator) = matching_bindings();
    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger,
    );
    let reply = service.handle(callback_request()).await.expect("callback");
    let CallbackReply::Claimed(claimed) = reply else {
        panic!("expected a claimed callback");
    };
    assert_eq!(
        claimed.outcome,
        CallbackOutcome::Failed {
            reason: attempts_v1::AuthorizationFailureReason::ExchangeInputLost,
            provider_error: None,
        }
    );
}

#[tokio::test]
async fn recovery_finishes_interrupted_attempts_without_sending() {
    let (_server, store) = fixture().await;
    let revision = begin(&store).await;
    let claim_id = CommandId::from_str("00000000-0000-4000-8000-000000000002").expect("claim id");
    store
        .transition(claim_id, &claim_transition(), revision)
        .await
        .expect("claim");

    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();
    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    assert_eq!(
        service.recover(ATTEMPT_ID).await.expect("recover claimed"),
        RecoveryOutcome::Failed
    );
    let (state, _) = store.load(ATTEMPT_ID).await.expect("load");
    assert_eq!(state.phase(), Some(attempts_v1::AuthorizationAttemptPhase::Failed));
    assert_eq!(exchanger.call_count(), 0);

    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();
    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    assert_eq!(
        service.recover(ATTEMPT_ID).await.expect("awaiting"),
        RecoveryOutcome::NotClaimed
    );
    assert!(matches!(
        service.handle(callback_request()).await.expect("callback"),
        CallbackReply::Claimed(_)
    ));
    assert_eq!(exchanger.call_count(), 1);
    assert_eq!(
        service.recover(ATTEMPT_ID).await.expect("recover exchanging"),
        RecoveryOutcome::OutcomeUnknown
    );
    let (state, _) = store.load(ATTEMPT_ID).await.expect("load");
    assert_eq!(
        state.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::OutcomeUnknown)
    );
    assert_eq!(exchanger.call_count(), 1);
}

#[tokio::test]
async fn expired_callbacks_are_neutral() {
    let (_server, store) = fixture().await;
    begin(&store).await;
    let exchanger = RecordingExchanger::new(store.clone(), || Ok(staged_response()));
    let (browser, initiator) = matching_bindings();
    let (service, _, _) = test_service(
        store.clone(),
        Some(verified_state()),
        browser,
        initiator,
        exchange_origin(),
        false,
        exchanger.clone(),
    );
    let service = service.with_clock(|| 2_000_000_000);

    assert_eq!(
        service.handle(callback_request()).await.expect("expired"),
        CallbackReply::Neutral
    );
    let (state, _) = store.load(ATTEMPT_ID).await.expect("load");
    assert_eq!(
        state.phase(),
        Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent)
    );
    assert_eq!(exchanger.call_count(), 0);
}
