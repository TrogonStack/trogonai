use super::OAuthExchangeStateBinder;
use super::RegisteredExchangeCallers;
#[cfg(feature = "connector-authority")]
use super::startup::connector_native_code_exchange;
#[cfg(feature = "connector-authority")]
use crate::capsule::CapsuleCaller;
use crate::capsule::{CapsuleServiceRegistration, StaticCapsuleRegistry, UnavailableCapsuleRegistry};
use crate::oauth_state::{
    OAuthStateAudience, OAuthStateClaims, OAuthStateEnvironment, OAuthStateKeyEntry, OAuthStateKeyMaterial,
    OAuthStateKeyRing, OAuthStateKeyRingAdapter,
};
#[cfg(feature = "connector-authority")]
use crate::stage_custody::{AuthorizationCodeStageDispatcher, StageCallerIdentity};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(feature = "connector-authority")]
use trogon_connector_control::authorization_attempts::{
    AttemptStore, AttemptTransition, AuthorizationAttemptState, BeginAuthorization,
};
use trogon_credential_domain::RuntimeServiceId;
#[cfg(feature = "connector-authority")]
use trogon_decider_runtime::CommandId;
use trogon_key_management::TenantId;
#[cfg(feature = "connector-authority")]
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::{State, state};
use trogonai_connections_proto::authorization_attempts::v1alpha1::{StateNonceId, StateSigningKeyVersion};
use zeroize::Zeroizing;

use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use grpc_nats_micro::ContentType;
use nkeys::{KeyPair, XKey};
use trogon_std::SecretString;
use trogon_std::time::FixedEpochClock;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, ConnectionOwner, ConnectorReleaseId,
    ConnectorReleaseRef, Digest, GrantedAuthority, Issuer, ProjectResourceParent, ProviderAppId, ProviderAppParent,
    ProviderAppRef, ProviderScope, ScopeEvidence, access_expiry,
};
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;
use trogonai_connections_proto::authorization_attempts::v1alpha1::{
    AuthorizationAttemptPhase, AuthorizationRequest, AuthorizationTarget, CallbackBinding, ExchangeOrigin, RedirectUri,
    RequestedAuthority,
};
use trogonai_connections_proto::catalog::v1alpha1::{PkceRequirement, ScopeOmission};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{TokenBundle, TokenEndpointError};
use trogonai_secrets_exchange_proto::v1alpha1::{
    ExchangeAuthorizationCodeRequest, ExchangeAuthorizationCodeResponse, ExchangeFailureReason,
    exchange_authorization_code_response,
};

use crate::capsule::CapsuleScope;
use crate::provider_grants::{
    ClientAuthentication, OAuthResponseSpec, ProviderGrantError, ProviderHttpError, ProviderRefusal, ProviderTokens,
    ProviderUncertainty, ScopeNormalization, ScopeSeparator, TokenEndpoint, UncertaintyReason,
};
use crate::{RequesterXkey, SealedValue, TenantAccount};

use super::admission::{
    AdmissionDenial, AdmittedAuthorizationCodeExchange, AdmittedExchangeCaller, AttemptSourceError,
    AuthorizationAttemptSource, AuthorizationCodeAdmission, AuthorizationCodeAdmissionError,
    AuthorizationCodeAdmissionVerifier, CallerAdmissionError, CodeExchangeProfileSource, ExchangeCaller,
    ExchangeCallerRegistry, ProfileSourceError, ReviewedCodeExchangeProfile,
};
use super::custody::{AuthorizationCodeCustody, ExchangeFailure, ExchangeOutcome, ExchangeRecoveryOutcome};
use super::journal::{ExchangeJournalStore, JournalStoreError, StoreExchangeJournal, StoredExchangeJournalEntry};
use super::ports::{
    AuthorizationCodeEffect, AuthorizationCodeEffectRequest, AuthorizationCodeStage, CapsuleConsumeFailure,
    ClaimOutcome, DurableExchangeClaim, ExchangeClaim, ExchangeJournal, ExchangeOperationId, ExchangeRecord,
    ExchangeStateBinder, OpenFailure, OpenedAuthorizationCode, PkceCapsuleConsumer, RecordedExchangeFailure,
    SealedAuthorizationCodeOpener, SealedVerifierOpener, StageAuthorizationCodeRequest, StageFailure,
    StagedAuthorizationCode, StateBindError, XkeySealedCodeOpener, XkeySealedVerifierOpener,
};
use super::wire::ExchangeAuthorizationCodeReply;

const NOW: u64 = 1_800_000_000;
const ATTEMPT: &str = "attempt-3";
const PROJECT: &str = "project-7";
const REDIRECT: &str = "https://console.example.invalid/oauth/callback";

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant")
}

fn parent() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: ProjectId {
            value: PROJECT.to_owned(),
        }
        .into(),
    }
}

fn release() -> ConnectorReleaseRef {
    ConnectorReleaseRef {
        release_id: ConnectorReleaseId {
            value: "release-v1".to_owned(),
        }
        .into(),
        definition_digest: Digest {
            algorithm: "sha256".to_owned(),
            value: vec![3; 32],
        }
        .into(),
        resource_parent: Default::default(),
    }
}

fn app() -> ProviderAppRef {
    ProviderAppRef {
        provider_app_id: ProviderAppId {
            value: "app".to_owned(),
        }
        .into(),
        resource_parent: ProviderAppParent {
            scope: Some(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::provider_app_parent::Scope::Project(Box::new(parent())),
            ),
        }
        .into(),
    }
}

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: AuthorizationAttemptId {
            value: ATTEMPT.to_owned(),
        }
        .into(),
        resource_parent: parent().into(),
    }
}

fn capsule_ref() -> SecretRef {
    SecretRef { id: "c".repeat(43) }
}

fn staged_ref() -> SecretRef {
    crate::stage_custody::staged_secret_ref_for_attempt(&AuthorizationAttemptId {
        value: ATTEMPT.to_owned(),
    })
}

fn request() -> AuthorizationRequest {
    AuthorizationRequest {
        authority: RequestedAuthority {
            required_scopes: vec![ProviderScope {
                value: "read".to_owned(),
            }],
            optional_scopes: vec![ProviderScope {
                value: "write".to_owned(),
            }],
        }
        .into(),
        resource: None.into(),
        redirect_uri: RedirectUri {
            value: REDIRECT.to_owned(),
        }
        .into(),
        expected_issuer: Issuer {
            value: "https://issuer.example.invalid".to_owned(),
        }
        .into(),
        response_issuer_required: false,
        discovery: None.into(),
    }
}

fn target() -> AuthorizationTarget {
    AuthorizationTarget {
        connection_id: ConnectionId {
            value: "connection".to_owned(),
        }
        .into(),
        owner: ConnectionOwner { owner: None }.into(),
        connector_release: release().into(),
        provider_app: app().into(),
        reconnect: None.into(),
        resource_parent: parent().into(),
        own_grant: None.into(),
    }
}

fn attempt() -> AuthorizationAttempt {
    AuthorizationAttempt {
        attempt_id: AuthorizationAttemptId {
            value: ATTEMPT.to_owned(),
        }
        .into(),
        target: target().into(),
        request: request().into(),
        callback: CallbackBinding::default().into(),
        capsule_ref: capsule_ref().into(),
        expires_at: Timestamp {
            seconds: NOW as i64 + 600,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        phase: AuthorizationAttemptPhase::Exchanging.into(),
        exchange_origin: ExchangeOrigin {
            host: "provider.example.invalid".to_owned(),
            port: 443,
        }
        .into(),
        captured: None.into(),
        authorization_generation: None,
        failure: None.into(),
        resource_parent: parent().into(),
    }
}

fn profile() -> ReviewedCodeExchangeProfile {
    ReviewedCodeExchangeProfile {
        connector_release: release(),
        provider_app: app(),
        token_endpoint: TokenEndpoint::parse("https://provider.example.invalid/token").expect("endpoint"),
        client_authentication: ClientAuthentication::None {
            client_id: Some("client".to_owned()),
        },
        response: OAuthResponseSpec::rfc6749(ScopeNormalization::Exact, ScopeSeparator::Space),
        fixed_parameters: vec![("audience".to_owned(), "provider".to_owned())],
        issuer: "https://issuer.example.invalid".to_owned(),
        scope_omission: ScopeOmission::GrantEqualsRequest,
        pkce: PkceRequirement::S256,
        refresh_optional: false,
    }
}

fn caller(tenant: &TenantAccount) -> ExchangeCaller {
    ExchangeCaller::from_subject(&format!(
        "{}.secrets.v1.service.connections.SecretExchangeService.ExchangeAuthorizationCode",
        tenant.as_str()
    ))
    .expect("caller")
}

fn admitted(tenant: &TenantAccount) -> AdmittedAuthorizationCodeExchange {
    let sender = RequesterXkey::parse(&XKey::new().public_key()).expect("sender xkey");
    AdmittedAuthorizationCodeExchange::new(
        AdmittedExchangeCaller::new(caller(tenant), sender),
        attempt(),
        profile(),
    )
}

#[tokio::test]
async fn exchange_caller_uses_only_the_registered_connections_sender_key() {
    let account = tenant();
    let connections = caller(&account);
    let sender = RequesterXkey::parse(&XKey::new().public_key()).unwrap();
    let registration = CapsuleServiceRegistration::new(
        account.clone(),
        connections.service().clone(),
        RuntimeServiceId::new("broker").unwrap(),
        RequesterXkey::parse(&XKey::new().public_key()).unwrap(),
    );
    let unpinned = RegisteredExchangeCallers::new(StaticCapsuleRegistry::new([registration.clone()]).unwrap());
    assert_eq!(
        unpinned.admit(&connections).await,
        Err(CallerAdmissionError::Unavailable)
    );

    let registered = RegisteredExchangeCallers::new(
        StaticCapsuleRegistry::new([registration.with_callback_sender_xkey(sender.clone())]).unwrap(),
    );
    assert_eq!(registered.admit(&connections).await.unwrap().sender_xkey(), &sender);
    assert_eq!(
        registered.admit(&caller(&tenant())).await,
        Err(CallerAdmissionError::Denied)
    );

    let broker = ExchangeCaller::from_subject(&format!(
        "{account}.secrets.v1.service.broker.SecretExchangeService.ExchangeAuthorizationCode"
    ))
    .unwrap();
    assert_eq!(registered.admit(&broker).await, Err(CallerAdmissionError::Denied));
    assert_eq!(
        RegisteredExchangeCallers::new(UnavailableCapsuleRegistry)
            .admit(&connections)
            .await,
        Err(CallerAdmissionError::Unavailable)
    );
}

#[tokio::test]
async fn live_state_binder_requires_exact_tenant_and_committed_state_claims() {
    let account = tenant();
    let environment =
        OAuthStateEnvironment::new(TenantId::new("tenant-node").unwrap(), "test", "console.example.invalid").unwrap();
    let key = OAuthStateKeyEntry::active(
        1,
        environment.tenant.clone(),
        environment.purpose.clone(),
        NOW as i64,
        OAuthStateKeyMaterial::new(Zeroizing::new([9; 32])),
    )
    .unwrap();
    let ring = OAuthStateKeyRingAdapter::new(
        OAuthStateKeyRing::new(environment, 1, vec![key], Arc::new(|| NOW as i64)).unwrap(),
    );
    let binder = OAuthExchangeStateBinder::new(account.clone(), ring.clone());
    let mut attempt = attempt();
    let nonce = StateNonceId {
        value: "nonce-1".to_owned(),
    };
    attempt.callback = CallbackBinding {
        state_nonce_id: nonce.clone().into(),
        state_signing_version: StateSigningKeyVersion { value: 1 }.into(),
        ..Default::default()
    }
    .into();
    let claims = OAuthStateClaims {
        attempt_id: attempt.attempt_id.as_option().unwrap().clone(),
        nonce_id: nonce,
        audience: OAuthStateAudience {
            environment: "test".to_owned(),
            callback_host: "console.example.invalid".to_owned(),
        },
        expires_at: attempt.expires_at.as_option().unwrap().clone(),
        signing_key_version: StateSigningKeyVersion { value: 1 },
    };
    let seal_state = |claims| SecretString::new(ring.sign(claims).unwrap()).unwrap();
    let state = seal_state(claims.clone());
    let exchange = |account, attempt| {
        AdmittedAuthorizationCodeExchange::new(admitted(account).caller().clone(), attempt, profile())
    };
    let current = exchange(&account, attempt.clone());
    assert_eq!(binder.bind(&current, &state).await, Ok(()));
    assert_eq!(
        binder.bind(&exchange(&tenant(), attempt), &state).await,
        Err(StateBindError::Denied)
    );
    let signed_wrong_nonce = seal_state(OAuthStateClaims {
        nonce_id: StateNonceId {
            value: "nonce-2".to_owned(),
        },
        ..claims
    });
    assert_eq!(
        binder.bind(&current, &signed_wrong_nonce).await,
        Err(StateBindError::Denied)
    );
    ring.revoke(1).unwrap();
    assert_eq!(binder.bind(&current, &state).await, Err(StateBindError::Denied));
}

#[cfg(feature = "connector-authority")]
#[tokio::test]
async fn native_startup_bridge_composes_authoritative_attempt_and_state() {
    #[derive(Clone, Debug, thiserror::Error)]
    #[error("fake attempt store failure")]
    struct FakeAttemptStoreError;

    #[derive(Clone)]
    struct FakeAttemptStore(AuthorizationAttempt);

    impl AttemptStore for FakeAttemptStore {
        type Error = FakeAttemptStoreError;

        async fn load_attempt(
            &self,
            _parent: &ProjectResourceParent,
            _attempt_id: &str,
        ) -> Result<(AuthorizationAttemptState, Option<u64>), Self::Error> {
            Ok((
                AuthorizationAttemptState(State {
                    state: Some(state::State::Present(Box::new(self.0.clone()))),
                }),
                Some(1),
            ))
        }

        async fn begin_attempt(
            &self,
            _command_id: CommandId,
            _command: BeginAuthorization,
        ) -> Result<u64, Self::Error> {
            Err(FakeAttemptStoreError)
        }

        async fn transition_attempt(
            &self,
            _command_id: CommandId,
            _command: AttemptTransition,
            _expected_revision: u64,
        ) -> Result<u64, Self::Error> {
            Err(FakeAttemptStoreError)
        }

        async fn recover_attempt_command(
            &self,
            _parent: &ProjectResourceParent,
            _attempt_id: &str,
            _command_id: CommandId,
        ) -> Result<Option<u64>, Self::Error> {
            Err(FakeAttemptStoreError)
        }
    }

    let account = tenant();
    let mut committed_attempt = attempt();
    let nonce = StateNonceId {
        value: "nonce-1".to_owned(),
    };
    committed_attempt.callback = CallbackBinding {
        state_nonce_id: nonce.clone().into(),
        state_signing_version: StateSigningKeyVersion { value: 1 }.into(),
        ..Default::default()
    }
    .into();

    let sender = RequesterXkey::parse(&XKey::new().public_key()).expect("sender xkey");
    let registration = CapsuleServiceRegistration::new(
        account.clone(),
        RuntimeServiceId::new("connections").expect("connections service"),
        RuntimeServiceId::new("broker").expect("broker service"),
        RequesterXkey::parse(&XKey::new().public_key()).expect("broker recipient"),
    );
    let callers =
        StaticCapsuleRegistry::new([registration.with_callback_sender_xkey(sender)]).expect("static caller registry");

    let environment = OAuthStateEnvironment::new(
        TenantId::new("tenant-node").expect("tenant node"),
        "test",
        "console.example.invalid",
    )
    .expect("state environment");
    let key = OAuthStateKeyEntry::active(
        1,
        environment.tenant.clone(),
        environment.purpose.clone(),
        NOW as i64,
        OAuthStateKeyMaterial::new(Zeroizing::new([7; 32])),
    )
    .expect("state key");
    let ring = OAuthStateKeyRingAdapter::new(
        OAuthStateKeyRing::new(environment, 1, vec![key], Arc::new(|| NOW as i64)).expect("state ring"),
    );
    let stage = AuthorizationCodeStageDispatcher::new(
        (),
        StageCallerIdentity {
            tenant: account.clone(),
            service: RuntimeServiceId::new("connections").expect("connections service"),
        },
        (),
        (),
        (),
        (),
        (),
    );
    let exchange = connector_native_code_exchange(
        account.clone(),
        parent(),
        callers,
        FakeAttemptStore(committed_attempt.clone()),
        FakeProfileSource { profile: Ok(profile()) },
        FixedEpochClock::from_secs(NOW),
        (),
        (),
        ring.clone(),
        (),
        stage,
        CapsuleCaller::from_registered_service(
            account.clone(),
            RuntimeServiceId::new("broker").expect("broker service"),
        ),
        RequesterXkey::parse(&XKey::new().public_key()).expect("reply key"),
    );

    let admitted = exchange
        .admission
        .admit(&caller(&account), &wire_request())
        .await
        .expect("authoritative attempt should admit");
    assert_eq!(admitted.attempt(), &committed_attempt);

    let claims = OAuthStateClaims {
        attempt_id: committed_attempt.attempt_id.as_option().expect("attempt id").clone(),
        nonce_id: nonce,
        audience: OAuthStateAudience {
            environment: "test".to_owned(),
            callback_host: "console.example.invalid".to_owned(),
        },
        expires_at: committed_attempt
            .expires_at
            .as_option()
            .expect("attempt expiry")
            .clone(),
        signing_key_version: StateSigningKeyVersion { value: 1 },
    };
    let state = SecretString::new(ring.sign(claims).expect("signed state")).expect("state");
    assert_eq!(exchange.state_binder.bind(&admitted, &state).await, Ok(()));
}

fn wire_request() -> ExchangeAuthorizationCodeRequest {
    ExchangeAuthorizationCodeRequest {
        attempt_ref: attempt_ref().into(),
        capsule_ref: capsule_ref().into(),
        provider_app: app().into(),
        connector_release: release().into(),
        authorization_server_metadata_digest: None.into(),
        redirect_uri: REDIRECT.to_owned(),
        resource: None.into(),
        xkey_sealed_code: vec![1, 2, 3],
        xkey_sealed_state: vec![4, 5, 6],
    }
}

fn tokens() -> ProviderTokens {
    ProviderTokens {
        access_token: SecretString::new("access").expect("access"),
        refresh_token: Some(SecretString::new("refresh").expect("refresh")),
        access_expiry: AccessExpiry {
            evidence: Some(access_expiry::Evidence::Unknown(Default::default())),
        },
        refresh_token_expires_at: None,
        earliest_refresh_at: None,
        granted_scope: Some(vec!["read".to_owned(), "write".to_owned()]),
        issued_token_type: None,
    }
}

fn staged() -> StagedAuthorizationCode {
    let staged_secret_ref = staged_ref();
    StagedAuthorizationCode {
        staged_secret_ref: staged_secret_ref.clone(),
        bundle: TokenBundle {
            secret_version_ref: SecretVersionRef {
                secret: staged_secret_ref.into(),
                version: 1,
            }
            .into(),
            refresh_token_expires_at: None.into(),
            granted_authority: GrantedAuthority {
                scopes: Vec::new(),
                resource_refs: Vec::new(),
                evidence: ScopeEvidence::ProviderReported.into(),
            }
            .into(),
            access_expiry: tokens().access_expiry.into(),
        },
    }
}

#[derive(Clone)]
struct FixtureAdmission {
    result: Result<AdmittedAuthorizationCodeExchange, AdmissionDenial>,
}

impl FixtureAdmission {
    fn ok(admitted: AdmittedAuthorizationCodeExchange) -> Self {
        Self { result: Ok(admitted) }
    }

    fn denied() -> Self {
        Self {
            result: Err(AdmissionDenial::Denied),
        }
    }
}

impl AuthorizationCodeAdmission for FixtureAdmission {
    async fn admit(
        &self,
        _caller: &ExchangeCaller,
        _request: &ExchangeAuthorizationCodeRequest,
    ) -> Result<AdmittedAuthorizationCodeExchange, AdmissionDenial> {
        self.result.clone()
    }
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("journal unavailable")]
struct JournalError;

#[derive(Clone)]
struct MemoryJournal {
    state: Arc<Mutex<Option<ExchangeRecord>>>,
    events: Arc<Mutex<Vec<&'static str>>>,
    fail_claim: bool,
}

#[derive(Clone, Default)]
struct MemoryExchangeJournalStore {
    entries: Arc<Mutex<HashMap<String, StoredExchangeJournalEntry>>>,
    revisions: Arc<Mutex<u64>>,
}

impl ExchangeJournalStore for MemoryExchangeJournalStore {
    async fn create(&self, key: &str, value: Vec<u8>) -> Result<(), JournalStoreError> {
        let mut entries = self.entries.lock().unwrap();
        if entries.contains_key(key) {
            return Err(JournalStoreError::AlreadyExists);
        }
        let mut revision = self.revisions.lock().unwrap();
        *revision += 1;
        entries.insert(
            key.to_owned(),
            StoredExchangeJournalEntry {
                revision: *revision,
                value,
            },
        );
        Ok(())
    }

    async fn read(&self, key: &str) -> Result<Option<StoredExchangeJournalEntry>, JournalStoreError> {
        Ok(self.entries.lock().unwrap().get(key).cloned())
    }

    async fn update(&self, key: &str, value: Vec<u8>, revision: u64) -> Result<bool, JournalStoreError> {
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.get_mut(key) else {
            return Ok(false);
        };
        if entry.revision != revision {
            return Ok(false);
        }
        let mut next_revision = self.revisions.lock().unwrap();
        *next_revision += 1;
        entry.revision = *next_revision;
        entry.value = value;
        Ok(true)
    }
}

impl MemoryJournal {
    fn new(events: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            state: Arc::new(Mutex::new(None)),
            events,
            fail_claim: false,
        }
    }

    fn failing(events: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            fail_claim: true,
            ..Self::new(events)
        }
    }

    fn with_record(events: Arc<Mutex<Vec<&'static str>>>, record: ExchangeRecord) -> Self {
        Self {
            state: Arc::new(Mutex::new(Some(record))),
            events,
            fail_claim: false,
        }
    }
}

impl ExchangeJournal for MemoryJournal {
    type Error = JournalError;

    async fn claim(&self, claim: ExchangeClaim) -> Result<ClaimOutcome, Self::Error> {
        self.events.lock().unwrap().push("claim");
        if self.fail_claim {
            return Err(JournalError);
        }
        let mut state = self.state.lock().unwrap();
        if let Some(record) = state.clone() {
            return Ok(ClaimOutcome::Existing(record));
        }
        *state = Some(ExchangeRecord::Pending { claim: claim.clone() });
        Ok(ClaimOutcome::Claimed(DurableExchangeClaim::from_durable_append(claim)))
    }

    async fn record_outcome_unknown(&self, _claim: &ExchangeClaim) -> Result<(), Self::Error> {
        self.events.lock().unwrap().push("outcome_unknown");
        let mut state = self.state.lock().unwrap();
        if let Some(record) = state.as_mut() {
            *record = match record.clone() {
                ExchangeRecord::Pending { claim } | ExchangeRecord::OutcomeUnknown { claim } => {
                    ExchangeRecord::OutcomeUnknown { claim }
                }
                other => other,
            };
        }
        Ok(())
    }

    async fn record_staged(&self, _claim: &ExchangeClaim, staged: StagedAuthorizationCode) -> Result<(), Self::Error> {
        self.events.lock().unwrap().push("staged");
        let mut state = self.state.lock().unwrap();
        if let Some(record) = state.as_mut() {
            *record = match record.clone() {
                ExchangeRecord::Pending { claim } | ExchangeRecord::OutcomeUnknown { claim } => {
                    ExchangeRecord::Staged { claim, staged }
                }
                other => other,
            };
        }
        Ok(())
    }

    async fn record_failed(&self, _claim: &ExchangeClaim, failure: RecordedExchangeFailure) -> Result<(), Self::Error> {
        self.events.lock().unwrap().push("failed");
        let mut state = self.state.lock().unwrap();
        if let Some(record) = state.as_mut() {
            *record = match record.clone() {
                ExchangeRecord::Pending { claim } | ExchangeRecord::OutcomeUnknown { claim } => {
                    ExchangeRecord::Failed { claim, failure }
                }
                other => other,
            };
        }
        Ok(())
    }

    async fn load(&self, _attempt_ref: &AuthorizationAttemptRef) -> Result<Option<ExchangeRecord>, Self::Error> {
        Ok(self.state.lock().unwrap().clone())
    }
}

#[derive(Clone)]
struct FakeCapsule {
    result: Result<SealedValue, CapsuleConsumeFailure>,
    events: Arc<Mutex<Vec<&'static str>>>,
    calls: Arc<Mutex<usize>>,
}

impl FakeCapsule {
    fn new(events: Arc<Mutex<Vec<&'static str>>>, result: Result<SealedValue, CapsuleConsumeFailure>) -> Self {
        Self {
            result,
            events,
            calls: Arc::new(Mutex::new(0)),
        }
    }
}

impl PkceCapsuleConsumer for FakeCapsule {
    async fn consume(
        &self,
        _capsule_ref: &SecretRef,
        _scope: CapsuleScope,
    ) -> Result<SealedValue, CapsuleConsumeFailure> {
        self.events.lock().unwrap().push("capsule");
        *self.calls.lock().unwrap() += 1;
        self.result.clone()
    }
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("open failed")]
struct OpenError;

#[derive(Clone)]
struct FakeCodeOpener {
    result: Result<OpenedAuthorizationCode, OpenError>,
    events: Arc<Mutex<Vec<&'static str>>>,
    calls: Arc<Mutex<usize>>,
}

impl FakeCodeOpener {
    fn new(events: Arc<Mutex<Vec<&'static str>>>, result: Result<OpenedAuthorizationCode, OpenError>) -> Self {
        Self {
            result,
            events,
            calls: Arc::new(Mutex::new(0)),
        }
    }
}

impl SealedAuthorizationCodeOpener for FakeCodeOpener {
    type Error = OpenError;

    async fn open(
        &self,
        _caller: &AdmittedExchangeCaller,
        _sealed_code: &[u8],
        _sealed_state: &[u8],
    ) -> Result<OpenedAuthorizationCode, Self::Error> {
        self.events.lock().unwrap().push("open_code");
        *self.calls.lock().unwrap() += 1;
        self.result.clone()
    }

    fn classify(&self, _error: &Self::Error) -> OpenFailure {
        OpenFailure::Denied
    }
}

#[derive(Clone)]
struct FakeVerifierOpener {
    result: Result<SecretString, OpenError>,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl FakeVerifierOpener {
    fn new(events: Arc<Mutex<Vec<&'static str>>>, result: Result<SecretString, OpenError>) -> Self {
        Self { result, events }
    }
}

impl SealedVerifierOpener for FakeVerifierOpener {
    type Error = OpenError;

    async fn open(&self, _sealed_verifier: &SealedValue) -> Result<SecretString, Self::Error> {
        self.events.lock().unwrap().push("open_verifier");
        self.result.clone()
    }

    fn classify(&self, _error: &Self::Error) -> OpenFailure {
        OpenFailure::Integrity
    }
}

#[derive(Clone)]
struct FakeStateBinder {
    result: Result<(), StateBindError>,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl FakeStateBinder {
    fn new(events: Arc<Mutex<Vec<&'static str>>>, result: Result<(), StateBindError>) -> Self {
        Self { result, events }
    }
}

impl ExchangeStateBinder for FakeStateBinder {
    async fn bind(
        &self,
        _exchange: &AdmittedAuthorizationCodeExchange,
        _state: &SecretString,
    ) -> Result<(), StateBindError> {
        self.events.lock().unwrap().push("bind_state");
        self.result
    }
}

#[derive(Clone)]
enum FakeEffectOutcome {
    Tokens(ProviderTokens),
    Uncertain,
    InvalidGrant,
    ClientAuthentication,
    RateLimited(Option<Duration>),
    Unreachable,
    InvalidResponse,
    Rejected(TokenEndpointError),
}

impl FakeEffectOutcome {
    fn result(&self) -> Result<ProviderTokens, ProviderGrantError> {
        match self {
            Self::Tokens(tokens) => Ok(tokens.clone()),
            Self::Uncertain => Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
                reason: UncertaintyReason::NoResponse,
                replay_safe: false,
            })),
            Self::InvalidGrant => Err(ProviderGrantError::Refused(ProviderRefusal::InvalidGrant)),
            Self::ClientAuthentication => Err(ProviderGrantError::Refused(ProviderRefusal::ClientAuthentication)),
            Self::RateLimited(retry_after) => Err(ProviderGrantError::Refused(ProviderRefusal::RateLimited {
                retry_after: *retry_after,
            })),
            Self::Unreachable => Err(ProviderGrantError::Unreachable(ProviderHttpError::Unreachable)),
            Self::InvalidResponse => Err(ProviderGrantError::Refused(ProviderRefusal::InvalidResponse)),
            Self::Rejected(error) => Err(ProviderGrantError::Refused(ProviderRefusal::Rejected { error: *error })),
        }
    }
}

#[derive(Clone)]
struct FakeEffect {
    outcome: FakeEffectOutcome,
    requests: Arc<Mutex<Vec<AuthorizationCodeEffectRequest>>>,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl FakeEffect {
    fn new(events: Arc<Mutex<Vec<&'static str>>>, outcome: FakeEffectOutcome) -> Self {
        Self {
            outcome,
            requests: Arc::new(Mutex::new(Vec::new())),
            events,
        }
    }
}

impl AuthorizationCodeEffect for FakeEffect {
    async fn exchange(&self, request: AuthorizationCodeEffectRequest) -> Result<ProviderTokens, ProviderGrantError> {
        self.events.lock().unwrap().push("effect");
        self.requests.lock().unwrap().push(request);
        self.outcome.result()
    }
}

#[derive(Clone)]
struct FakeStage {
    stage_result: Result<StagedAuthorizationCode, StageFailure>,
    staged_result: Result<Option<StagedAuthorizationCode>, StageFailure>,
    requests: Arc<Mutex<Vec<StageAuthorizationCodeRequest>>>,
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl FakeStage {
    fn new(events: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            stage_result: Ok(staged()),
            staged_result: Ok(None),
            requests: Arc::new(Mutex::new(Vec::new())),
            events,
        }
    }
}

impl AuthorizationCodeStage for FakeStage {
    type Error = StageFailure;

    async fn stage(&self, request: StageAuthorizationCodeRequest) -> Result<StagedAuthorizationCode, Self::Error> {
        self.events.lock().unwrap().push("stage");
        self.requests.lock().unwrap().push(request);
        self.stage_result.clone()
    }

    async fn staged(
        &self,
        _attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<StagedAuthorizationCode>, Self::Error> {
        self.events.lock().unwrap().push("staged_read");
        self.staged_result.clone()
    }

    fn classify(&self, error: &Self::Error) -> StageFailure {
        *error
    }
}

struct Fixture {
    tenant: TenantAccount,
    events: Arc<Mutex<Vec<&'static str>>>,
    admission: FixtureAdmission,
    journal: MemoryJournal,
    capsule: FakeCapsule,
    opener: FakeCodeOpener,
    verifier: FakeVerifierOpener,
    binder: FakeStateBinder,
    effect: FakeEffect,
    stage: FakeStage,
}

impl Fixture {
    fn new() -> Self {
        let tenant = tenant();
        let events = Arc::new(Mutex::new(Vec::new()));
        Self {
            admission: FixtureAdmission::ok(admitted(&tenant)),
            journal: MemoryJournal::new(Arc::clone(&events)),
            capsule: FakeCapsule::new(
                Arc::clone(&events),
                Ok(SealedValue::new(vec![9]).expect("sealed verifier")),
            ),
            opener: FakeCodeOpener::new(
                Arc::clone(&events),
                Ok(OpenedAuthorizationCode {
                    code: SecretString::new("code").expect("code"),
                    state: SecretString::new("state").expect("state"),
                }),
            ),
            verifier: FakeVerifierOpener::new(
                Arc::clone(&events),
                Ok(SecretString::new("verifier").expect("verifier")),
            ),
            binder: FakeStateBinder::new(Arc::clone(&events), Ok(())),
            effect: FakeEffect::new(Arc::clone(&events), FakeEffectOutcome::Tokens(tokens())),
            stage: FakeStage::new(Arc::clone(&events)),
            tenant,
            events,
        }
    }

    fn caller(&self) -> ExchangeCaller {
        caller(&self.tenant)
    }

    fn custody(
        &self,
    ) -> AuthorizationCodeCustody<
        FixtureAdmission,
        MemoryJournal,
        FakeCapsule,
        FakeCodeOpener,
        FakeVerifierOpener,
        FakeStateBinder,
        FakeEffect,
        FakeStage,
    > {
        AuthorizationCodeCustody::new(
            self.admission.clone(),
            self.journal.clone(),
            self.capsule.clone(),
            self.opener.clone(),
            self.verifier.clone(),
            self.binder.clone(),
            self.effect.clone(),
            self.stage.clone(),
        )
    }
}

#[tokio::test]
async fn exchange_claims_before_consuming_inputs_and_stages_once() {
    let fixture = Fixture::new();
    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    let ExchangeOutcome::Staged(staged_outcome) = outcome else {
        panic!("expected a staged outcome");
    };
    assert_eq!(staged_outcome, staged());
    assert_eq!(
        *fixture.events.lock().unwrap(),
        vec![
            "claim",
            "open_code",
            "bind_state",
            "capsule",
            "open_verifier",
            "effect",
            "stage",
            "staged",
        ]
    );
    assert_eq!(*fixture.capsule.calls.lock().unwrap(), 1);
    assert_eq!(fixture.effect.requests.lock().unwrap().len(), 1);
    let effect = &fixture.effect.requests.lock().unwrap()[0];
    assert_eq!(effect.code.as_str(), "code");
    assert_eq!(effect.code_verifier.as_str(), "verifier");
    assert_eq!(effect.redirect_uri, REDIRECT);
    assert_eq!(effect.resource, None);
    assert_eq!(
        effect.fixed_parameters,
        vec![("audience".to_owned(), "provider".to_owned())]
    );
    assert_eq!(effect.intent.operation_id().as_str(), "authorization-code-attempt-3");
    assert_eq!(fixture.stage.requests.lock().unwrap().len(), 1);
    let stage = &fixture.stage.requests.lock().unwrap()[0];
    assert_eq!(stage.tokens.access_token.as_str(), "access");
    assert_eq!(stage.requested_scopes, vec!["read".to_owned(), "write".to_owned()]);
    assert_eq!(stage.required_scopes, vec!["read".to_owned()]);
    assert!(matches!(
        fixture.journal.state.lock().unwrap().as_ref(),
        Some(ExchangeRecord::Staged { .. })
    ));
}

#[tokio::test]
async fn a_failed_claim_stops_before_capsule_code_or_effect() {
    let mut fixture = Fixture::new();
    fixture.journal = MemoryJournal::failing(Arc::clone(&fixture.events));

    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    assert_eq!(outcome, ExchangeOutcome::Failed(ExchangeFailure::unavailable()));
    assert_eq!(*fixture.events.lock().unwrap(), vec!["claim"]);
    assert_eq!(*fixture.capsule.calls.lock().unwrap(), 0);
    assert!(fixture.effect.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn admission_denial_does_not_claim_or_consume() {
    let mut fixture = Fixture::new();
    fixture.admission = FixtureAdmission::denied();

    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    assert_eq!(outcome, ExchangeOutcome::Failed(ExchangeFailure::denied()));
    assert!(fixture.events.lock().unwrap().is_empty());
    assert!(fixture.journal.state.lock().unwrap().is_none());
}

#[tokio::test]
async fn a_replayed_claim_has_no_send_right() {
    let mut fixture = Fixture::new();
    let claim = ExchangeClaim {
        attempt_ref: attempt_ref(),
        operation_id: ExchangeOperationId::for_attempt(ATTEMPT).expect("operation"),
    };
    fixture.journal = MemoryJournal::with_record(Arc::clone(&fixture.events), ExchangeRecord::OutcomeUnknown { claim });

    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    assert_eq!(outcome, ExchangeOutcome::Failed(ExchangeFailure::outcome_unknown()));
    assert_eq!(*fixture.events.lock().unwrap(), vec!["claim", "outcome_unknown"]);
    assert_eq!(*fixture.capsule.calls.lock().unwrap(), 0);
    assert!(fixture.effect.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_existing_stage_is_denied_without_a_second_effect() {
    let mut fixture = Fixture::new();
    let claim = ExchangeClaim {
        attempt_ref: attempt_ref(),
        operation_id: ExchangeOperationId::for_attempt(ATTEMPT).expect("operation"),
    };
    fixture.journal = MemoryJournal::with_record(
        Arc::clone(&fixture.events),
        ExchangeRecord::Staged {
            claim,
            staged: staged(),
        },
    );

    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    assert_eq!(outcome, ExchangeOutcome::Failed(ExchangeFailure::denied()));
    assert!(fixture.effect.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_uncertain_provider_outcome_is_not_replayed_and_recovers_from_stage() {
    let mut fixture = Fixture::new();
    fixture.effect = FakeEffect::new(Arc::clone(&fixture.events), FakeEffectOutcome::Uncertain);

    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    assert_eq!(outcome, ExchangeOutcome::Failed(ExchangeFailure::outcome_unknown()));
    assert_eq!(fixture.effect.requests.lock().unwrap().len(), 1);
    assert!(matches!(
        fixture.journal.state.lock().unwrap().as_ref(),
        Some(ExchangeRecord::OutcomeUnknown { .. })
    ));

    fixture.stage.staged_result = Ok(Some(staged()));
    let recovered = fixture.custody().recover(&attempt_ref()).await;
    assert_eq!(recovered, ExchangeRecoveryOutcome::Staged(staged()));
    assert_eq!(fixture.effect.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn exchange_and_recovery_reject_a_stage_from_another_attempt() {
    let mut fixture = Fixture::new();
    let mut other_stage = staged();
    let other_ref = crate::stage_custody::staged_secret_ref_for_attempt(&AuthorizationAttemptId {
        value: "another-attempt".to_owned(),
    });
    other_stage.staged_secret_ref = other_ref.clone();
    other_stage.bundle.secret_version_ref.as_option_mut().unwrap().secret = other_ref.into();
    fixture.stage.stage_result = Ok(other_stage.clone());

    let custody = fixture.custody();
    let outcome = custody.exchange(&fixture.caller(), wire_request()).await;
    assert_eq!(outcome, ExchangeOutcome::Failed(ExchangeFailure::outcome_unknown()));

    fixture.stage.staged_result = Ok(Some(other_stage.clone()));
    let recovered = fixture.custody().recover(&attempt_ref()).await;
    assert_eq!(recovered, ExchangeRecoveryOutcome::OutcomeUnknown);
    assert_eq!(fixture.effect.requests.lock().unwrap().len(), 1);

    let claim = ExchangeClaim {
        attempt_ref: attempt_ref(),
        operation_id: ExchangeOperationId::for_attempt(ATTEMPT).expect("operation"),
    };
    fixture.journal = MemoryJournal::with_record(
        Arc::clone(&fixture.events),
        ExchangeRecord::Staged {
            claim,
            staged: other_stage,
        },
    );
    let recovered = fixture.custody().recover(&attempt_ref()).await;
    assert_eq!(recovered, ExchangeRecoveryOutcome::OutcomeUnknown);
    assert_eq!(fixture.effect.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn recovery_without_a_stage_fails_without_an_effect() {
    let mut fixture = Fixture::new();
    let claim = ExchangeClaim {
        attempt_ref: attempt_ref(),
        operation_id: ExchangeOperationId::for_attempt(ATTEMPT).expect("operation"),
    };
    fixture.journal = MemoryJournal::with_record(Arc::clone(&fixture.events), ExchangeRecord::Pending { claim });
    fixture.stage.staged_result = Ok(None);

    let recovered = fixture.custody().recover(&attempt_ref()).await;

    assert_eq!(
        recovered,
        ExchangeRecoveryOutcome::Failed(ExchangeFailure::outcome_unknown())
    );
    assert!(fixture.effect.requests.lock().unwrap().is_empty());
    assert!(matches!(
        fixture.journal.state.lock().unwrap().as_ref(),
        Some(ExchangeRecord::Failed { .. })
    ));
}

#[tokio::test]
async fn a_code_open_failure_leaves_the_capsule_unconsumed() {
    let mut fixture = Fixture::new();
    fixture.opener = FakeCodeOpener::new(Arc::clone(&fixture.events), Err(OpenError));

    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    assert_eq!(outcome, ExchangeOutcome::Failed(ExchangeFailure::denied()));
    assert_eq!(*fixture.capsule.calls.lock().unwrap(), 0);
    assert!(fixture.effect.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_state_bind_failure_leaves_the_capsule_unconsumed() {
    let mut fixture = Fixture::new();
    fixture.binder = FakeStateBinder::new(Arc::clone(&fixture.events), Err(StateBindError::Denied));

    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    assert_eq!(outcome, ExchangeOutcome::Failed(ExchangeFailure::denied()));
    assert_eq!(*fixture.capsule.calls.lock().unwrap(), 0);
    assert!(fixture.effect.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_verifier_open_failure_does_not_call_the_provider() {
    let mut fixture = Fixture::new();
    fixture.verifier = FakeVerifierOpener::new(Arc::clone(&fixture.events), Err(OpenError));

    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    assert_eq!(
        outcome,
        ExchangeOutcome::Failed(ExchangeFailure::new(ExchangeFailureReason::Internal))
    );
    assert_eq!(*fixture.capsule.calls.lock().unwrap(), 1);
    assert!(fixture.effect.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn provider_refusals_map_to_the_typed_exchange_failure() {
    let cases = [
        (
            FakeEffectOutcome::InvalidGrant,
            ExchangeFailure {
                reason: ExchangeFailureReason::ProviderRejected,
                provider_error: Some(TokenEndpointError::InvalidGrant),
                retry_after: None,
            },
        ),
        (
            FakeEffectOutcome::ClientAuthentication,
            ExchangeFailure::new(ExchangeFailureReason::ClientAuthenticationRejected),
        ),
        (
            FakeEffectOutcome::RateLimited(Some(Duration::from_secs(5))),
            ExchangeFailure {
                reason: ExchangeFailureReason::ProviderRateLimited,
                provider_error: None,
                retry_after: Some(Duration::from_secs(5)),
            },
        ),
        (
            FakeEffectOutcome::Unreachable,
            ExchangeFailure::new(ExchangeFailureReason::ProviderUnreachable),
        ),
        (
            FakeEffectOutcome::InvalidResponse,
            ExchangeFailure::new(ExchangeFailureReason::ResponseInvalid),
        ),
        (
            FakeEffectOutcome::Rejected(TokenEndpointError::InvalidTarget),
            ExchangeFailure {
                reason: ExchangeFailureReason::ProviderRejected,
                provider_error: Some(TokenEndpointError::InvalidTarget),
                retry_after: None,
            },
        ),
    ];

    for (effect, expected) in cases {
        let mut fixture = Fixture::new();
        fixture.effect = FakeEffect::new(Arc::clone(&fixture.events), effect);
        let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;
        assert_eq!(outcome, ExchangeOutcome::Failed(expected));
        assert_eq!(fixture.effect.requests.lock().unwrap().len(), 1);
        assert!(matches!(
            fixture.journal.state.lock().unwrap().as_ref(),
            Some(ExchangeRecord::Failed { .. })
        ));
    }
}

#[tokio::test]
async fn a_stage_conflict_is_uncertain_and_not_retried() {
    let mut fixture = Fixture::new();
    fixture.stage.stage_result = Err(StageFailure::Conflict);

    let outcome = fixture.custody().exchange(&fixture.caller(), wire_request()).await;

    assert_eq!(outcome, ExchangeOutcome::Failed(ExchangeFailure::outcome_unknown()));
    assert_eq!(fixture.effect.requests.lock().unwrap().len(), 1);
    assert!(matches!(
        fixture.journal.state.lock().unwrap().as_ref(),
        Some(ExchangeRecord::OutcomeUnknown { .. })
    ));
}

#[tokio::test]
async fn the_durable_journal_claims_once_and_never_overwrites_a_terminal_record() {
    let journal = StoreExchangeJournal::new(MemoryExchangeJournalStore::default());
    let claim = ExchangeClaim {
        attempt_ref: attempt_ref(),
        operation_id: ExchangeOperationId::for_attempt(ATTEMPT).expect("operation"),
    };

    let ClaimOutcome::Claimed(durable) = journal.claim(claim.clone()).await.expect("claim") else {
        panic!("the first claim must win");
    };
    assert_eq!(durable.claim(), &claim);
    assert!(matches!(
        journal.claim(claim.clone()).await.expect("replay"),
        ClaimOutcome::Existing(ExchangeRecord::Pending { .. })
    ));

    journal.record_staged(&claim, staged()).await.expect("stage");
    assert!(matches!(
        journal.load(&attempt_ref()).await.expect("load"),
        Some(ExchangeRecord::Staged { .. })
    ));

    journal
        .record_failed(
            &claim,
            RecordedExchangeFailure {
                reason: ExchangeFailureReason::Internal,
                provider_error: None,
                retry_after: None,
            },
        )
        .await
        .expect("terminal records are idempotent");
    assert!(matches!(
        journal.load(&attempt_ref()).await.expect("load"),
        Some(ExchangeRecord::Staged { .. })
    ));
}

#[tokio::test]
async fn the_durable_journal_round_trips_typed_failures() {
    let journal = StoreExchangeJournal::new(MemoryExchangeJournalStore::default());
    let claim = ExchangeClaim {
        attempt_ref: attempt_ref(),
        operation_id: ExchangeOperationId::for_attempt(ATTEMPT).expect("operation"),
    };
    journal.claim(claim.clone()).await.expect("claim");
    let failure = RecordedExchangeFailure {
        reason: ExchangeFailureReason::ProviderRateLimited,
        provider_error: Some(TokenEndpointError::InvalidGrant),
        retry_after: Some(Duration::from_millis(1500)),
    };

    journal.record_failed(&claim, failure.clone()).await.expect("failure");

    let Some(ExchangeRecord::Failed { failure: recovered, .. }) = journal.load(&attempt_ref()).await.expect("load")
    else {
        panic!("expected a failed record");
    };
    assert_eq!(recovered, failure);
}

#[derive(Clone)]
struct FakeCallerRegistry {
    result: Result<AdmittedExchangeCaller, CallerAdmissionError>,
}

impl ExchangeCallerRegistry for FakeCallerRegistry {
    async fn admit(&self, _caller: &ExchangeCaller) -> Result<AdmittedExchangeCaller, CallerAdmissionError> {
        self.result.clone()
    }
}

#[derive(Clone)]
struct FakeAttemptSource {
    attempt: Option<AuthorizationAttempt>,
}

impl AuthorizationAttemptSource for FakeAttemptSource {
    async fn load(
        &self,
        _tenant: &TenantAccount,
        _attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<AuthorizationAttempt>, AttemptSourceError> {
        Ok(self.attempt.clone())
    }
}

#[derive(Clone)]
struct FakeProfileSource {
    profile: Result<ReviewedCodeExchangeProfile, ProfileSourceError>,
}

impl CodeExchangeProfileSource for FakeProfileSource {
    async fn profile(
        &self,
        _tenant: &TenantAccount,
        _connector_release: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectorReleaseRef,
        _provider_app: &ProviderAppRef,
        _request: &AuthorizationRequest,
    ) -> Result<ReviewedCodeExchangeProfile, ProfileSourceError> {
        self.profile.clone()
    }
}

fn admission_verifier(
    tenant: &TenantAccount,
    attempt: AuthorizationAttempt,
    profile: ReviewedCodeExchangeProfile,
) -> AuthorizationCodeAdmissionVerifier<FakeCallerRegistry, FakeAttemptSource, FakeProfileSource, FixedEpochClock> {
    let sender = RequesterXkey::parse(&XKey::new().public_key()).expect("sender");
    AuthorizationCodeAdmissionVerifier::new(
        FakeCallerRegistry {
            result: Ok(AdmittedExchangeCaller::new(caller(tenant), sender)),
        },
        FakeAttemptSource { attempt: Some(attempt) },
        FakeProfileSource { profile: Ok(profile) },
        FixedEpochClock::from_secs(NOW),
    )
}

#[tokio::test]
async fn admission_accepts_only_the_exact_attempt_request_and_profile() {
    let tenant = tenant();
    let admission = admission_verifier(&tenant, attempt(), profile());

    let admitted = admission
        .admit(&caller(&tenant), &wire_request())
        .await
        .expect("admitted");
    assert_eq!(admitted.attempt().attempt_id.as_option().unwrap().value, ATTEMPT);
    assert_eq!(admitted.redirect_uri(), Some(REDIRECT));

    let mut wrong_redirect = wire_request();
    wrong_redirect.redirect_uri = "https://attacker.example.invalid/callback".to_owned();
    assert!(matches!(
        admission.admit(&caller(&tenant), &wrong_redirect).await,
        Err(AuthorizationCodeAdmissionError::Denied)
    ));

    let mut wrong_app = wire_request();
    wrong_app.provider_app = ProviderAppRef {
        provider_app_id: ProviderAppId {
            value: "other".to_owned(),
        }
        .into(),
        ..app()
    }
    .into();
    assert!(matches!(
        admission.admit(&caller(&tenant), &wrong_app).await,
        Err(AuthorizationCodeAdmissionError::Denied)
    ));

    let mut wrong_capsule = wire_request();
    wrong_capsule.capsule_ref = SecretRef { id: "x".repeat(43) }.into();
    assert!(matches!(
        admission.admit(&caller(&tenant), &wrong_capsule).await,
        Err(AuthorizationCodeAdmissionError::Denied)
    ));
}

#[tokio::test]
async fn admission_requires_exchanging_phase_and_an_unexpired_attempt() {
    let tenant = tenant();
    let mut claimed = attempt();
    claimed.phase = AuthorizationAttemptPhase::CallbackClaimed.into();
    let admission = admission_verifier(&tenant, claimed, profile());
    assert!(matches!(
        admission.admit(&caller(&tenant), &wire_request()).await,
        Err(AuthorizationCodeAdmissionError::Denied)
    ));

    let mut expired = attempt();
    expired.expires_at = Timestamp {
        seconds: NOW as i64 - 1,
        nanos: 0,
        ..Default::default()
    }
    .into();
    let admission = admission_verifier(&tenant, expired, profile());
    assert!(matches!(
        admission.admit(&caller(&tenant), &wire_request()).await,
        Err(AuthorizationCodeAdmissionError::Denied)
    ));
}

#[tokio::test]
async fn admission_requires_the_reviewed_s256_profile() {
    let tenant = tenant();
    let mut exempt = profile();
    exempt.pkce = PkceRequirement::ConfidentialClientExemption;
    let admission = admission_verifier(&tenant, attempt(), exempt);
    assert!(matches!(
        admission.admit(&caller(&tenant), &wire_request()).await,
        Err(AuthorizationCodeAdmissionError::Denied)
    ));
}

#[tokio::test]
async fn admission_fails_closed_without_an_attempt() {
    let tenant = tenant();
    let sender = RequesterXkey::parse(&XKey::new().public_key()).expect("sender");
    let admission = AuthorizationCodeAdmissionVerifier::new(
        FakeCallerRegistry {
            result: Ok(AdmittedExchangeCaller::new(caller(&tenant), sender)),
        },
        FakeAttemptSource { attempt: None },
        FakeProfileSource { profile: Ok(profile()) },
        FixedEpochClock::from_secs(NOW),
    );

    assert!(matches!(
        admission.admit(&caller(&tenant), &wire_request()).await,
        Err(AuthorizationCodeAdmissionError::Denied)
    ));
}

#[test]
fn exchange_caller_reads_only_the_exchange_subject() {
    let tenant = tenant();
    let subject = format!(
        "{}.secrets.v1.service.connections.SecretExchangeService.ExchangeAuthorizationCode",
        tenant.as_str()
    );
    let caller = ExchangeCaller::from_subject(&subject).expect("caller");
    assert_eq!(caller.tenant(), &tenant);
    assert_eq!(caller.service().as_str(), "connections");

    let capsule = format!(
        "{}.secrets.v1.service.connections.SecretExchangeService.ConsumeTransactionCapsule",
        tenant.as_str()
    );
    assert!(ExchangeCaller::from_subject(&capsule).is_err());
    assert!(ExchangeCaller::from_subject("not-a-subject").is_err());
}

#[test]
fn wire_reply_round_trips_staged_and_failure_results() {
    let staged = staged();
    let reply = ExchangeAuthorizationCodeReply::of(Ok(staged.clone()));
    let decoded = ExchangeAuthorizationCodeResponse::decode_from_slice(&reply.encode(ContentType::Protobuf).unwrap())
        .expect("decode staged");
    match decoded.result {
        Some(exchange_authorization_code_response::Result::Staged(actual)) => {
            assert_eq!(actual.staged_secret_ref.as_option(), Some(&staged.staged_secret_ref));
            assert_eq!(actual.bundle.as_option(), Some(&staged.bundle));
        }
        other => panic!("expected staged, got {other:?}"),
    }

    let failure = ExchangeFailure {
        reason: ExchangeFailureReason::ProviderRateLimited,
        provider_error: None,
        retry_after: Some(Duration::from_secs(5)),
    };
    let reply = ExchangeAuthorizationCodeReply::of(Err(failure));
    let decoded = ExchangeAuthorizationCodeResponse::decode_from_slice(&reply.encode(ContentType::Protobuf).unwrap())
        .expect("decode failure");
    match decoded.result {
        Some(exchange_authorization_code_response::Result::Failed(actual)) => {
            assert_eq!(
                actual.reason.as_known(),
                Some(ExchangeFailureReason::ProviderRateLimited)
            );
            assert_eq!(actual.retry_after.as_option().unwrap().seconds, 5);
        }
        other => panic!("expected failure, got {other:?}"),
    }
}

#[tokio::test]
async fn xkey_adapters_open_code_state_and_verifier_from_their_registered_senders() {
    let service = XKey::new();
    let connections = XKey::new();
    let broker = XKey::new();
    let tenant = tenant();

    let service_public = XKey::from_public_key(&service.public_key()).unwrap();
    let broker_public = XKey::from_public_key(&broker.public_key()).unwrap();
    let sealed_code = connections.seal(b"code", &service_public).unwrap();
    let sealed_state = connections.seal(b"state", &service_public).unwrap();
    let sealed_verifier = service.seal(b"verifier", &broker_public).unwrap();

    let code_opener =
        XkeySealedCodeOpener::from_seed(&SecretString::new(service.seed().unwrap()).unwrap()).expect("code opener");
    let caller = AdmittedExchangeCaller::new(
        caller(&tenant),
        RequesterXkey::parse(&connections.public_key()).unwrap(),
    );
    let opened = code_opener
        .open(&caller, &sealed_code, &sealed_state)
        .await
        .expect("opened callback");
    assert_eq!(opened.code.as_str(), "code");
    assert_eq!(opened.state.as_str(), "state");

    let verifier_opener = XkeySealedVerifierOpener::from_seed(
        &SecretString::new(broker.seed().unwrap()).unwrap(),
        RequesterXkey::parse(&service.public_key()).unwrap(),
    )
    .expect("verifier opener");
    let verifier = verifier_opener
        .open(&SealedValue::new(sealed_verifier).unwrap())
        .await
        .expect("opened verifier");
    assert_eq!(verifier.as_str(), "verifier");
}

#[test]
fn staged_facts_must_name_the_same_version() {
    let mut staged = staged();
    assert!(staged.is_consistent());
    staged.bundle.secret_version_ref = SecretVersionRef {
        secret: SecretRef { id: "x".repeat(43) }.into(),
        version: 2,
    }
    .into();
    assert!(!staged.is_consistent());
}
