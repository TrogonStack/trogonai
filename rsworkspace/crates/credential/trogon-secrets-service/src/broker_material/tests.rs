use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use buffa::{Message, MessageField};
use sha2::{Digest, Sha256};
use trogon_credential_domain::{CredentialOwnerId, CredentialVersion};
use trogon_secret_store::{
    SecretMaterial, SecretStoreCasError, SecretStoreTokenSetCompareAndSet, SecretStoreTokenSetGet, TokenSetId,
    TokenSetLocator, TokenSetRef, TokenSetStoreError,
};
use trogon_std::time::FixedEpochClock;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, ConnectionRef, CredentialBinding, CredentialOperationId, CredentialRoleName,
    Digest as TypesDigest, GrantedAuthority, PrincipalId, ProjectResourceParent, ProviderScope, ScopeEvidence,
    access_expiry::Evidence,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{CredentialRefreshRef, CustodyOperationRef};
use trogonai_credential_broker_proto::v1alpha1::ReplaceRejectedAccess;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionEvidence, AcquisitionPurpose, AcquisitionRecipient, AcquisitionRef, CredentialReply,
    SealedCredentialReply, acquisition_purpose, credential_reply,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialPurpose, RefreshTrigger, TokenBundle};

use crate::broker::ports::{CustodyMaterial, CustodyMaterialRequest, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest};
use crate::provider_grants::{
    ClientAuthentication, OAuthResponseSpec, ProviderGrantEffects, ProviderHttp, ProviderHttpError,
    ProviderHttpRequest, ProviderHttpResponse, ScopeNormalization, ScopeSeparator, TokenEndpoint,
};
use crate::{RequesterXkey, SealError};

use super::*;

const NOW: u64 = 1_000;

fn secret_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn store_ref(version: u64) -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::live(
            CredentialOwnerId::new("project-1").unwrap(),
            TokenSetId::new(secret_ref().id).unwrap(),
        ),
        CredentialVersion::new(version).unwrap(),
    )
}

fn tenant() -> NodeId {
    NodeId {
        value: "tenant-node".to_owned(),
    }
}

fn correlation() -> AuditCorrelationId {
    AuditCorrelationId {
        value: "audit-1".to_owned(),
    }
}

fn recipient_key() -> nkeys::XKey {
    nkeys::XKey::new()
}

fn recipient(public_key: &str) -> AcquisitionRecipient {
    AcquisitionRecipient {
        principal_id: MessageField::some(PrincipalId {
            value: "runtime".to_owned(),
        }),
        registration_revision: 1,
        recovery_fence: 1,
        reply_key_sha256: Sha256::digest(public_key.as_bytes()).to_vec(),
    }
}

fn acceptance(recipient: AcquisitionRecipient) -> AcquisitionEvidence {
    AcquisitionEvidence {
        connection_ref: MessageField::some(ConnectionRef::default()),
        credential_role: MessageField::some(CredentialRoleName {
            value: "oauth".to_owned(),
        }),
        recipient: MessageField::some(recipient),
        request_digest: MessageField::some(TypesDigest::default()),
        authorization_generation: 1,
        correlation_id: MessageField::some(correlation()),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
        ..Default::default()
    }
}

fn request(recipient: AcquisitionRecipient) -> CustodyMaterialRequest {
    CustodyMaterialRequest {
        operation: CustodyOperationRef {
            acquisition_ref: MessageField::some(AcquisitionRef {
                tenant_id: MessageField::some(tenant()),
                resource_parent: MessageField::default(),
                acquisition_id: MessageField::default(),
            }),
            credential_operation_id: MessageField::some(CredentialOperationId {
                value: "custody-op".to_owned(),
            }),
        },
        acceptance: acceptance(recipient),
        credential_generation: 1,
        correlation_id: correlation(),
    }
}

fn binding() -> CredentialBinding {
    CredentialBinding {
        role: MessageField::some(CredentialRoleName {
            value: "oauth".to_owned(),
        }),
        secret_ref: MessageField::some(secret_ref()),
        binding_generation: 1,
        borrowed: false,
    }
}

fn seal_binding(generation: u64) -> TokenSetSealBinding {
    TokenSetSealBinding {
        tenant_id: tenant(),
        secret_ref: secret_ref(),
        purpose: CredentialPurpose::Live,
        bundle_generation: generation,
    }
}

fn selected() -> SelectedCredential {
    SelectedCredential {
        secret_ref: secret_ref(),
        store_ref: store_ref(3),
        binding: binding(),
        lifecycle: CredentialLifecycleView::Active,
        bundle_generation: 1,
        last_fence: 1,
        unsettled_refresh: false,
        seal_binding: seal_binding(1),
    }
}

fn unknown_expiry() -> AccessExpiry {
    AccessExpiry {
        evidence: Some(Evidence::Unknown(Box::default())),
    }
}

fn opened() -> OpenedTokenSet {
    OpenedTokenSet {
        access_token: trogon_std::SecretString::new("access-1").unwrap(),
        refresh_token: Some(trogon_std::SecretString::new("refresh-1").unwrap()),
        access_expiry: unknown_expiry(),
        refresh_token_expires_at: None,
        earliest_refresh_at: None,
        granted_scope: Some(vec!["read".to_owned()]),
        bundle_generation: 1,
        operation_id: "custody-op".to_owned(),
        fence: 1,
    }
}

fn validity() -> ValidityPolicy {
    ValidityPolicy::new(Duration::from_secs(300), Duration::from_secs(30))
}

#[derive(Clone)]
struct FakeBindings {
    selected: SelectedCredential,
}

impl CredentialBindingSource for FakeBindings {
    async fn select(&self, _request: &CustodyMaterialRequest) -> Result<SelectedCredential, BindingError> {
        Ok(self.selected.clone())
    }
}

#[derive(Clone)]
struct FakeStore {
    calls: Arc<Mutex<usize>>,
    token_sets: Arc<Mutex<Vec<TokenSetRef>>>,
    material: SecretMaterial,
    error: Option<TokenSetStoreError>,
}

impl FakeStore {
    fn new(material: SecretMaterial) -> Self {
        Self {
            calls: Arc::new(Mutex::new(0)),
            token_sets: Arc::new(Mutex::new(Vec::new())),
            material,
            error: None,
        }
    }

    fn token_sets(&self) -> Vec<TokenSetRef> {
        self.token_sets.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl SecretStoreTokenSetGet for FakeStore {
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        _correlation_id: &trogon_credential_domain::AuditCorrelationId,
    ) -> Result<SecretMaterial, TokenSetStoreError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.token_sets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(token_set.clone());
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(self.material.clone()),
        }
    }
}

#[derive(Clone)]
struct FakeKeyPolicy {
    calls: Arc<Mutex<usize>>,
    decisions: Arc<Mutex<Vec<KeyPolicyDecision>>>,
    senders: Arc<Mutex<Vec<(RefreshDispatch, TokenSetRef)>>>,
}

impl FakeKeyPolicy {
    fn new(decisions: Vec<KeyPolicyDecision>) -> Self {
        Self {
            calls: Arc::new(Mutex::new(0)),
            decisions: Arc::new(Mutex::new(decisions)),
            senders: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl KeyPolicy for FakeKeyPolicy {
    type Error = Infallible;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        let mut decisions = self.decisions.lock().unwrap_or_else(PoisonError::into_inner);
        if decisions.is_empty() {
            Ok(KeyPolicyDecision::Eligible)
        } else {
            Ok(decisions.remove(0))
        }
    }

    async fn recheck_refresh_sender(
        &self,
        request: KeyPolicyRequest,
        dispatch: &DurableRefreshDispatch,
        original: &TokenSetRef,
    ) -> Result<KeyPolicyDecision, Self::Error> {
        self.senders
            .lock()
            .unwrap()
            .push((dispatch.dispatch().clone(), original.clone()));
        self.recheck(request).await
    }
}

#[derive(Clone)]
struct FakeOpener {
    opened: OpenedTokenSet,
    calls: Arc<Mutex<usize>>,
    error: Option<TokenSetOpenError>,
}

impl FakeOpener {
    fn new(opened: OpenedTokenSet) -> Self {
        Self {
            opened,
            calls: Arc::new(Mutex::new(0)),
            error: None,
        }
    }
}

impl TokenSetOpener for FakeOpener {
    async fn open(
        &self,
        _sealed: &[u8],
        _binding: &TokenSetSealBinding,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<OpenedTokenSet, TokenSetOpenError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        match self.error {
            Some(error) => Err(error),
            None => Ok(self.opened.clone()),
        }
    }
}

#[derive(Clone)]
struct FakeRecipients {
    key: nkeys::XKey,
    principal: PrincipalId,
    registration_revision: u64,
    recovery_fence: u64,
}

impl FakeRecipients {
    fn new(key: &nkeys::XKey) -> Self {
        Self {
            key: key.clone(),
            principal: PrincipalId {
                value: "runtime".to_owned(),
            },
            registration_revision: 1,
            recovery_fence: 1,
        }
    }
}

impl RecipientKeySource for FakeRecipients {
    async fn resolve_recipient(
        &self,
        _acquisition: &trogonai_credential_broker_proto::v1alpha1::AcquisitionRef,
        _recipient: &AcquisitionRecipient,
    ) -> Result<RegisteredRecipient, RecipientError> {
        Ok(RegisteredRecipient {
            principal_id: self.principal.clone(),
            registration_revision: self.registration_revision,
            recovery_fence: self.recovery_fence,
            xkey: RequesterXkey::parse(&self.key.public_key()).unwrap(),
        })
    }
}

#[derive(Clone, Default)]
struct FakeReplySealer {
    calls: Arc<Mutex<usize>>,
}

impl FakeReplySealer {
    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("fake journal failure")]
struct FakeError;

#[derive(Clone, Default)]
struct FakeJournal {
    log: Arc<Mutex<Vec<String>>>,
    fail_dispatch: bool,
    fail_commit: bool,
    tamper: bool,
}

impl FakeJournal {
    fn entries(&self) -> Vec<String> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl RefreshJournal for FakeJournal {
    type Error = FakeError;

    async fn append_dispatched(&self, dispatch: RefreshDispatch) -> Result<DurableRefreshDispatch, Self::Error> {
        if self.fail_dispatch {
            return Err(FakeError);
        }
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push("dispatch".to_owned());
        let mut stored = dispatch.clone();
        if self.tamper {
            stored.operation_id.value = "tampered".to_owned();
        }
        Ok(DurableRefreshDispatch::from_durable_append(stored))
    }

    async fn append_committed(
        &self,
        _secret_ref: SecretRef,
        _operation_id: CredentialOperationId,
        _bundle_generation: u64,
        _bundle: TokenBundle,
    ) -> Result<(), Self::Error> {
        if self.fail_commit {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push("commit-attempt".to_owned());
            return Err(FakeError);
        }
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push("commit".to_owned());
        Ok(())
    }

    async fn append_outcome_unknown(
        &self,
        _secret_ref: SecretRef,
        _operation_id: CredentialOperationId,
    ) -> Result<(), Self::Error> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push("unknown".to_owned());
        Ok(())
    }

    async fn append_rejected(&self, record: RefreshRejectedRecord) -> Result<(), Self::Error> {
        let label = match record.rejection {
            RefreshRejection::InvalidGrant => "rejected:invalid_grant",
            RefreshRejection::ProviderRateLimited { .. } => "rejected:rate_limited",
            RefreshRejection::ProviderUnreachable => "rejected:unreachable",
            RefreshRejection::ClientAuthenticationRejected => "rejected:client_auth",
            RefreshRejection::ProviderRejected { .. } => "rejected:provider",
        };
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(label.to_owned());
        Ok(())
    }

    async fn append_authority_widened(&self, _record: AuthorityWidened) -> Result<(), Self::Error> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push("widened".to_owned());
        Ok(())
    }
}

#[derive(Clone, Default)]
struct FakeRotations {
    log: Arc<Mutex<Vec<String>>>,
    fail: bool,
}

impl TokenSetRotationStore for FakeRotations {
    async fn compare_and_set(&self, rotation: TokenSetRotation) -> Result<RotatedTokenSet, RotationError> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push("cas".to_owned());
        if self.fail {
            return Err(RotationError::Conflict);
        }
        Ok(RotatedTokenSet {
            secret_version_ref: SecretVersionRef {
                secret: MessageField::some(rotation.secret_ref),
                version: rotation.expected_store_ref.version().get() + 1,
            },
        })
    }
}

#[tokio::test]
async fn rotation_passes_the_exact_store_reference_and_correlation_to_cas() {
    #[derive(Clone)]
    struct CheckedStore;

    impl SecretStoreTokenSetCompareAndSet for CheckedStore {
        async fn compare_and_set_token_set(
            &self,
            expected: &TokenSetRef,
            ciphertext: trogon_std::SecretString,
            audit: &trogon_credential_domain::AuditCorrelationId,
        ) -> Result<TokenSetRef, SecretStoreCasError> {
            assert_eq!(expected, &store_ref(3));
            assert_eq!(audit.as_str(), correlation().value);
            assert_eq!(
                super::rotation::decode_stored_token_set(&ciphertext).unwrap(),
                vec![9, 9, 9]
            );
            Ok(store_ref(4))
        }
    }

    let rotated = SecretStoreTokenSetRotation::new(CheckedStore)
        .compare_and_set(TokenSetRotation {
            secret_ref: secret_ref(),
            expected_store_ref: store_ref(3),
            correlation_id: trogon_credential_domain::AuditCorrelationId::new(correlation().value).unwrap(),
            new_generation: 2,
            operation_id: CredentialOperationId {
                value: "refresh-op".to_owned(),
            },
            fence: 2,
            sealed_value: vec![9, 9, 9],
        })
        .await
        .expect("rotation");
    assert_eq!(rotated.secret_version_ref.secret.as_option(), Some(&secret_ref()));
    assert_eq!(rotated.secret_version_ref.version, 4);
}

#[tokio::test]
async fn rotation_refuses_a_store_result_that_is_not_the_exact_successor() {
    #[derive(Clone)]
    struct WrongVersion;

    impl SecretStoreTokenSetCompareAndSet for WrongVersion {
        async fn compare_and_set_token_set(
            &self,
            _expected: &TokenSetRef,
            _value: trogon_std::SecretString,
            _audit: &trogon_credential_domain::AuditCorrelationId,
        ) -> Result<TokenSetRef, SecretStoreCasError> {
            Ok(store_ref(5))
        }
    }

    #[derive(Clone)]
    struct WrongIdentity;

    impl SecretStoreTokenSetCompareAndSet for WrongIdentity {
        async fn compare_and_set_token_set(
            &self,
            _expected: &TokenSetRef,
            _value: trogon_std::SecretString,
            _audit: &trogon_credential_domain::AuditCorrelationId,
        ) -> Result<TokenSetRef, SecretStoreCasError> {
            Ok(TokenSetRef::new(
                TokenSetLocator::live(
                    CredentialOwnerId::new("other-project").unwrap(),
                    TokenSetId::new(secret_ref().id).unwrap(),
                ),
                CredentialVersion::new(4).unwrap(),
            ))
        }
    }

    let rotation = TokenSetRotation {
        secret_ref: secret_ref(),
        expected_store_ref: store_ref(3),
        correlation_id: trogon_credential_domain::AuditCorrelationId::new(correlation().value).unwrap(),
        new_generation: 2,
        operation_id: CredentialOperationId {
            value: "refresh-op".to_owned(),
        },
        fence: 2,
        sealed_value: vec![9, 9, 9],
    };
    assert_eq!(
        SecretStoreTokenSetRotation::new(WrongVersion)
            .compare_and_set(rotation.clone())
            .await,
        Err(RotationError::Integrity)
    );
    assert_eq!(
        SecretStoreTokenSetRotation::new(WrongIdentity)
            .compare_and_set(rotation)
            .await,
        Err(RotationError::Integrity)
    );
}

#[derive(Clone, Default)]
struct FakeTokenSetSealer {
    plaintext: Arc<Mutex<Option<TokenSetPlaintext>>>,
    fail: bool,
    prepare_error: Option<TokenSetSealError>,
    lease_duration: Option<Duration>,
    log: Option<Arc<Mutex<Vec<String>>>>,
}

struct FakeSealingLease {
    sealer: FakeTokenSetSealer,
    deadline: tokio::time::Instant,
}

impl RefreshTokenSetSealer for FakeTokenSetSealer {
    type Prepared = FakeSealingLease;

    async fn prepare_refresh_seal(
        &self,
        _binding: &TokenSetSealBinding,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<Self::Prepared, TokenSetSealError> {
        if let Some(error) = self.prepare_error {
            return Err(error);
        }
        if let Some(log) = &self.log {
            log.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push("prepare".to_owned());
        }
        Ok(FakeSealingLease {
            sealer: self.clone(),
            deadline: tokio::time::Instant::now() + self.lease_duration.unwrap_or(Duration::from_secs(60)),
        })
    }
}

impl PreparedTokenSetSeal for FakeSealingLease {
    fn deadline(&self) -> tokio::time::Instant {
        self.deadline
    }

    fn seal(self, plaintext: &TokenSetPlaintext) -> Result<Vec<u8>, TokenSetSealError> {
        if self.sealer.fail {
            return Err(TokenSetSealError::Unavailable);
        }
        *self.sealer.plaintext.lock().unwrap_or_else(PoisonError::into_inner) = Some(plaintext.clone());
        Ok(vec![9, 9, 9])
    }
}

#[derive(Clone)]
struct FakeProfiles {
    profile: RefreshProfile,
}

impl RefreshProfileSource for FakeProfiles {
    async fn profile(
        &self,
        _request: &CustodyMaterialRequest,
        _selected: &SelectedCredential,
    ) -> Result<RefreshProfile, RefreshProfileError> {
        Ok(self.profile.clone())
    }
}

fn profile() -> RefreshProfile {
    RefreshProfile {
        operation_id: CredentialOperationId {
            value: "refresh-op".to_owned(),
        },
        fence: 2,
        token_endpoint: TokenEndpoint::parse_fixture("http://127.0.0.1:9/token").unwrap(),
        client_authentication: ClientAuthentication::None { client_id: None },
        scope: None,
        resource: None,
        fixed_parameters: Vec::new(),
        response: OAuthResponseSpec::rfc6749(ScopeNormalization::Exact, ScopeSeparator::Space),
        refresh_token_omission: RefreshTokenOmission::Consumed,
        granted_authority: GrantedAuthority {
            scopes: vec![
                ProviderScope {
                    value: "read".to_owned(),
                },
                ProviderScope {
                    value: "write".to_owned(),
                },
            ],
            resource_refs: Vec::new(),
            evidence: ScopeEvidence::ProviderReported.into(),
        },
        issuer: "https://issuer.example".to_owned(),
        store_ref: store_ref(3),
        seal_binding: seal_binding(1),
    }
}

#[derive(Clone)]
struct FakeProviderHttp {
    requests: Arc<Mutex<usize>>,
    response: Arc<Mutex<Option<Result<ProviderHttpResponse, ProviderHttpError>>>>,
    pause_on_post: Option<FakeKeyPolicy>,
    advance_on_post: Option<Duration>,
}

impl FakeProviderHttp {
    fn new(response: Result<ProviderHttpResponse, ProviderHttpError>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(0)),
            response: Arc::new(Mutex::new(Some(response))),
            pause_on_post: None,
            advance_on_post: None,
        }
    }

    fn requests(&self) -> usize {
        *self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait::async_trait]
impl ProviderHttp for FakeProviderHttp {
    async fn post(&self, _request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        *self.requests.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        if let Some(duration) = self.advance_on_post {
            tokio::time::advance(duration).await;
        }
        if let Some(policy) = &self.pause_on_post {
            policy
                .decisions
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(KeyPolicyDecision::Denied);
        }
        self.response
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .expect("one provider response")
    }
}

fn provider_response(status: u16, body: &str) -> Result<ProviderHttpResponse, ProviderHttpError> {
    Ok(ProviderHttpResponse {
        status,
        retry_after: None,
        body: body.as_bytes().to_vec(),
    })
}

type TestCoordinator = RefreshCoordinator<
    FakeBindings,
    FakeStore,
    FakeKeyPolicy,
    FakeOpener,
    FakeTokenSetSealer,
    FakeJournal,
    FakeRotations,
    FakeProfiles,
    FakeProviderHttp,
    FixedEpochClock,
>;

fn coordinator(
    http: FakeProviderHttp,
    journal: FakeJournal,
    rotations: FakeRotations,
    sealer: FakeTokenSetSealer,
) -> TestCoordinator {
    coordinator_with_profile(http, journal, rotations, sealer, profile())
}

fn coordinator_with_profile(
    http: FakeProviderHttp,
    journal: FakeJournal,
    rotations: FakeRotations,
    sealer: FakeTokenSetSealer,
    profile: RefreshProfile,
) -> TestCoordinator {
    let mut token_set = opened();
    token_set.refresh_token_expires_at = Some(UNIX_EPOCH + Duration::from_secs(NOW + 600));
    coordinator_with_material(http, journal, rotations, sealer, profile, token_set)
}

fn coordinator_with_material(
    http: FakeProviderHttp,
    journal: FakeJournal,
    rotations: FakeRotations,
    sealer: FakeTokenSetSealer,
    profile: RefreshProfile,
    token_set: OpenedTokenSet,
) -> TestCoordinator {
    RefreshCoordinator::new(
        FakeBindings { selected: selected() },
        FakeStore::new(SecretMaterial::Plaintext(
            trogon_std::SecretString::new("c2VhbGVk").unwrap(),
        )),
        http.pause_on_post
            .clone()
            .unwrap_or_else(|| FakeKeyPolicy::new(Vec::new())),
        FakeOpener::new(token_set),
        sealer,
        journal,
        rotations,
        FakeProfiles { profile },
        ProviderGrantEffects::new(http, || UNIX_EPOCH + Duration::from_secs(NOW)),
        FixedEpochClock::from_secs(NOW),
    )
}

fn refresh_request() -> RefreshRequest {
    let key = recipient_key();
    RefreshRequest {
        material: request(recipient(&key.public_key())),
        trigger: RefreshTrigger::OnDemand,
    }
}

#[tokio::test]
async fn earliest_refresh_at_guards_provider_dispatch_and_is_replaced_on_rotation() {
    for delay in [1, 0] {
        let mut current = opened();
        current.earliest_refresh_at = Some(UNIX_EPOCH + Duration::from_secs(NOW + delay));
        let mut reviewed = profile();
        reviewed.response.read_earliest_refresh_at = true;
        let http = FakeProviderHttp::new(provider_response(
            200,
            r#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600,"refresh_token":"new-refresh","earliest_refresh_at":4200}"#,
        ));
        let journal = FakeJournal::default();
        let sealer = FakeTokenSetSealer::default();
        let coordinator = coordinator_with_material(
            http.clone(),
            journal.clone(),
            FakeRotations::default(),
            sealer.clone(),
            reviewed,
            current,
        );
        let settlement = coordinator.refresh(refresh_request()).await.expect("settlement");
        if delay > 0 {
            assert!(matches!(
                settlement,
                RefreshSettlement::NotDispatched {
                    reason: PreDispatchRefusal::Unavailable
                }
            ));
            assert!(journal.entries().is_empty());
            assert_eq!(http.requests(), 0);
        } else {
            assert!(matches!(settlement, RefreshSettlement::Committed { .. }));
            assert_eq!(http.requests(), 1);
            let rotated = sealer.plaintext.lock().unwrap().clone().expect("rotation");
            assert_eq!(
                rotated.earliest_refresh_at,
                Some(UNIX_EPOCH + Duration::from_secs(4200))
            );
        }
    }
}

#[tokio::test]
async fn refresh_appends_write_ahead_then_rotates_and_commits() {
    let http = FakeProviderHttp::new(provider_response(
        200,
        r#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600,"refresh_token":"new-refresh","scope":"read"}"#,
    ));
    let journal = FakeJournal::default();
    let rotations = FakeRotations {
        log: Arc::clone(&journal.log),
        ..Default::default()
    };
    let sealer = FakeTokenSetSealer {
        log: Some(Arc::clone(&journal.log)),
        ..Default::default()
    };
    let coordinator = coordinator(http.clone(), journal.clone(), rotations.clone(), sealer.clone());

    let settlement = coordinator.refresh(refresh_request()).await.expect("refresh");
    assert!(matches!(
        settlement,
        RefreshSettlement::Committed {
            bundle_generation: 2,
            ..
        }
    ));
    assert_eq!(journal.entries(), vec!["prepare", "dispatch", "cas", "commit"]);
    assert_eq!(http.requests(), 1);
    let plaintext = sealer.plaintext.lock().unwrap().clone().expect("sealed");
    assert_eq!(plaintext.access_token.as_str(), "new-access");
    assert_eq!(
        plaintext.refresh_token.as_ref().map(|token| token.as_str()),
        Some("new-refresh")
    );
    assert_eq!(plaintext.bundle_generation, 2);
    assert_eq!(plaintext.operation_id, "refresh-op");
    assert_eq!(plaintext.fence, 2);
}

#[derive(Clone, Default)]
struct ObservedRefreshLink(Arc<Mutex<Option<CredentialRefreshRef>>>);

impl RefreshDispatchLink for ObservedRefreshLink {
    async fn link(&self, _operation: &CustodyOperationRef, refresh: CredentialRefreshRef) -> Result<(), ()> {
        *self.0.lock().unwrap() = Some(refresh);
        Ok(())
    }
}

#[tokio::test]
async fn refresh_links_to_the_connection_custody_project_across_projects() {
    let project = |value: &str| ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: value.to_owned(),
        }),
    };
    let custody_project = project("connection-custody");
    let mut request = refresh_request();
    request.material.operation.acquisition_ref = MessageField::some(AcquisitionRef {
        resource_parent: MessageField::some(project("execution")),
        ..request.material.operation.acquisition_ref.as_option().unwrap().clone()
    });
    request.material.acceptance.connection_ref = MessageField::some(ConnectionRef {
        resource_parent: MessageField::some(custody_project.clone()),
        ..ConnectionRef::default()
    });
    let link = ObservedRefreshLink::default();
    let profile = RefreshProfile {
        scope: Some(vec!["read".to_owned()]),
        ..profile()
    };
    let coordinator = coordinator_with_profile(
        FakeProviderHttp::new(provider_response(
            200,
            r#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600,"scope":"read"}"#,
        )),
        FakeJournal::default(),
        FakeRotations::default(),
        FakeTokenSetSealer::default(),
        profile.clone(),
    )
    .with_link(link.clone());

    coordinator.refresh(request).await.expect("refresh");
    let observed = link.0.lock().unwrap().clone().expect("durable link");
    assert_eq!(observed.resource_parent.as_option(), Some(&custody_project));
    let recovery = observed.recovery_inputs.as_option().expect("recovery inputs");
    assert_eq!(recovery.original_store_version, 3);
    assert_eq!(recovery.expected_bundle_generation, 1);
    assert_eq!(recovery.fence, profile.fence);
    assert_eq!(recovery.requested_scope.scopes[0].value, "read");
    assert_eq!(recovery.granted_authority.as_option(), Some(&profile.granted_authority));
}

#[tokio::test]
async fn refresh_with_an_omitted_replacement_does_not_retain_a_consumed_token() {
    let http = FakeProviderHttp::new(provider_response(
        200,
        r#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600}"#,
    ));
    let sealer = FakeTokenSetSealer::default();
    let coordinator = coordinator(http, FakeJournal::default(), FakeRotations::default(), sealer.clone());
    assert!(matches!(
        coordinator.refresh(refresh_request()).await.expect("refresh"),
        RefreshSettlement::Committed {
            bundle_generation: 2,
            ..
        }
    ));
    let plaintext = sealer.plaintext.lock().unwrap();
    let plaintext = plaintext.as_ref().expect("sealed");
    assert!(
        plaintext.refresh_token.is_none(),
        "consumed refresh material must be dropped"
    );
    assert!(plaintext.refresh_token_expires_at.is_none());
}

#[tokio::test]
async fn refresh_with_an_omitted_replacement_retains_a_reviewed_keep_current_token() {
    let http = FakeProviderHttp::new(provider_response(
        200,
        r#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600}"#,
    ));
    let sealer = FakeTokenSetSealer::default();
    let profile = RefreshProfile {
        refresh_token_omission: RefreshTokenOmission::KeepCurrent,
        ..profile()
    };
    let coordinator = coordinator_with_profile(
        http,
        FakeJournal::default(),
        FakeRotations::default(),
        sealer.clone(),
        profile,
    );
    assert!(matches!(
        coordinator.refresh(refresh_request()).await.expect("refresh"),
        RefreshSettlement::Committed {
            bundle_generation: 2,
            ..
        }
    ));
    let plaintext = sealer.plaintext.lock().unwrap();
    let plaintext = plaintext.as_ref().expect("sealed");
    assert_eq!(
        plaintext.refresh_token.as_ref().map(|token| token.as_str()),
        Some("refresh-1")
    );
    assert_eq!(
        plaintext.refresh_token_expires_at,
        Some(UNIX_EPOCH + Duration::from_secs(NOW + 600))
    );
}

#[tokio::test]
async fn denied_or_short_sealing_lease_does_not_dispatch_refresh() {
    for (sealer, reason) in [
        (
            FakeTokenSetSealer {
                prepare_error: Some(TokenSetSealError::KeyDenied),
                ..Default::default()
            },
            PreDispatchRefusal::KeyDenied,
        ),
        (
            FakeTokenSetSealer {
                lease_duration: Some(Duration::from_secs(20)),
                ..Default::default()
            },
            PreDispatchRefusal::Unavailable,
        ),
    ] {
        let http = FakeProviderHttp::new(provider_response(200, "{}"));
        let journal = FakeJournal::default();
        let coordinator = coordinator(http.clone(), journal.clone(), FakeRotations::default(), sealer);
        assert_eq!(
            coordinator.refresh(refresh_request()).await.expect("refresh"),
            RefreshSettlement::NotDispatched { reason }
        );
        assert!(journal.entries().is_empty());
        assert_eq!(http.requests(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn a_provider_refusal_received_after_lease_expiry_leaves_refresh_unsettled() {
    let mut http = FakeProviderHttp::new(provider_response(400, r#"{"error":"invalid_grant"}"#));
    http.advance_on_post = Some(Duration::from_secs(61));
    let journal = FakeJournal::default();
    let coordinator = coordinator(
        http.clone(),
        journal.clone(),
        FakeRotations::default(),
        FakeTokenSetSealer::default(),
    );

    let settlement = coordinator.refresh(refresh_request()).await.expect("refresh");
    assert!(matches!(settlement, RefreshSettlement::OutcomeUnknown { .. }));
    assert_eq!(journal.entries(), ["dispatch", "unknown"]);
    assert_eq!(http.requests(), 1);
}

#[tokio::test]
async fn a_key_pause_during_dispatch_does_not_strand_the_rotated_token() {
    let mut http = FakeProviderHttp::new(provider_response(
        200,
        r#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600,"refresh_token":"new-refresh"}"#,
    ));
    let policy = FakeKeyPolicy::new(Vec::new());
    http.pause_on_post = Some(policy.clone());
    let journal = FakeJournal::default();
    let rotations = FakeRotations {
        log: Arc::clone(&journal.log),
        ..Default::default()
    };
    let coordinator = coordinator(http.clone(), journal.clone(), rotations, FakeTokenSetSealer::default());
    assert!(matches!(
        coordinator.refresh(refresh_request()).await.expect("refresh"),
        RefreshSettlement::Committed { .. }
    ));
    assert_eq!(http.requests(), 1);
    assert_eq!(journal.entries(), vec!["dispatch", "cas", "commit"]);
    let senders = policy.senders.lock().unwrap();
    let [(sender, original)] = senders.as_slice() else {
        panic!("expected one acknowledged sender check");
    };
    assert_eq!(sender.operation_id.value, "refresh-op");
    assert_eq!(sender.secret_ref, secret_ref());
    assert_eq!(sender.fence, profile().fence);
    assert_eq!(*original, selected().store_ref);
    assert_eq!(
        policy.decisions.lock().expect("policy").as_slice(),
        [KeyPolicyDecision::Denied]
    );
}

#[tokio::test]
async fn a_failed_write_ahead_append_never_reaches_the_provider() {
    let http = FakeProviderHttp::new(provider_response(200, "{}"));
    let journal = FakeJournal {
        fail_dispatch: true,
        ..Default::default()
    };
    let coordinator = coordinator(
        http.clone(),
        journal,
        FakeRotations::default(),
        FakeTokenSetSealer::default(),
    );
    let settlement = coordinator.refresh(refresh_request()).await.expect("refresh");
    assert_eq!(
        settlement,
        RefreshSettlement::NotDispatched {
            reason: PreDispatchRefusal::Unavailable
        }
    );
    assert_eq!(http.requests(), 0);
}

#[tokio::test]
async fn recovery_redispatch_is_refused_without_its_evidence() {
    let http = FakeProviderHttp::new(provider_response(200, "{}"));
    let coordinator = coordinator(
        http.clone(),
        FakeJournal::default(),
        FakeRotations::default(),
        FakeTokenSetSealer::default(),
    );
    let mut request = refresh_request();
    request.trigger = RefreshTrigger::Recovery;
    let settlement = coordinator.refresh(request).await.expect("refresh");
    assert_eq!(
        settlement,
        RefreshSettlement::NotDispatched {
            reason: PreDispatchRefusal::InvalidProfile
        }
    );
    assert_eq!(http.requests(), 0);
}

#[tokio::test]
async fn a_tampered_write_ahead_receipt_is_an_integrity_failure() {
    let http = FakeProviderHttp::new(provider_response(200, "{}"));
    let journal = FakeJournal {
        tamper: true,
        ..Default::default()
    };
    let coordinator = coordinator(
        http.clone(),
        journal,
        FakeRotations::default(),
        FakeTokenSetSealer::default(),
    );
    assert_eq!(
        coordinator.refresh(refresh_request()).await.unwrap_err(),
        BrokerMaterialError::IntegrityFailure
    );
    assert_eq!(http.requests(), 0);
}

#[tokio::test]
async fn invalid_grant_is_a_distinct_durable_settlement() {
    let http = FakeProviderHttp::new(provider_response(400, r#"{"error":"invalid_grant"}"#));
    let journal = FakeJournal::default();
    let coordinator = coordinator(
        http.clone(),
        journal.clone(),
        FakeRotations::default(),
        FakeTokenSetSealer::default(),
    );
    let settlement = coordinator.refresh(refresh_request()).await.expect("refresh");
    assert!(matches!(settlement, RefreshSettlement::InvalidGrant { .. }));
    assert_eq!(journal.entries(), vec!["dispatch", "rejected:invalid_grant"]);
}

#[tokio::test]
async fn an_ambiguous_provider_status_is_outcome_unknown() {
    for status in [500, 302] {
        let http = FakeProviderHttp::new(provider_response(status, "{}"));
        let journal = FakeJournal::default();
        let coordinator = coordinator(
            http.clone(),
            journal.clone(),
            FakeRotations::default(),
            FakeTokenSetSealer::default(),
        );
        let settlement = coordinator.refresh(refresh_request()).await.expect("refresh");
        assert!(
            matches!(settlement, RefreshSettlement::OutcomeUnknown { .. }),
            "HTTP {status}"
        );
        assert_eq!(journal.entries(), vec!["dispatch", "unknown"]);
        assert_eq!(http.requests(), 1);
    }
}

#[tokio::test]
async fn a_cas_failure_after_provider_io_is_outcome_unknown() {
    let http = FakeProviderHttp::new(provider_response(
        200,
        r#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600}"#,
    ));
    let journal = FakeJournal::default();
    let rotations = FakeRotations {
        log: Arc::clone(&journal.log),
        fail: true,
    };
    let coordinator = coordinator(http, journal.clone(), rotations, FakeTokenSetSealer::default());
    let settlement = coordinator.refresh(refresh_request()).await.expect("refresh");
    assert!(matches!(settlement, RefreshSettlement::OutcomeUnknown { .. }));
    assert_eq!(journal.entries(), vec!["dispatch", "cas", "unknown"]);
}

#[tokio::test]
async fn a_lost_commit_append_after_rotation_is_outcome_unknown() {
    let http = FakeProviderHttp::new(provider_response(
        200,
        r#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600}"#,
    ));
    let journal = FakeJournal {
        fail_commit: true,
        ..Default::default()
    };
    let rotations = FakeRotations {
        log: Arc::clone(&journal.log),
        ..Default::default()
    };
    let coordinator = coordinator(http, journal.clone(), rotations, FakeTokenSetSealer::default());
    let settlement = coordinator.refresh(refresh_request()).await.expect("refresh");
    assert!(matches!(settlement, RefreshSettlement::OutcomeUnknown { .. }));
    assert_eq!(journal.entries(), vec!["dispatch", "cas", "commit-attempt", "unknown"]);
}

#[tokio::test]
async fn a_wider_provider_grant_is_never_promoted() {
    let http = FakeProviderHttp::new(provider_response(
        200,
        r#"{"access_token":"new-access","token_type":"Bearer","expires_in":3600,"scope":"read write admin"}"#,
    ));
    let journal = FakeJournal::default();
    let coordinator = coordinator(
        http,
        journal.clone(),
        FakeRotations::default(),
        FakeTokenSetSealer::default(),
    );
    let settlement = coordinator.refresh(refresh_request()).await.expect("refresh");
    assert!(matches!(settlement, RefreshSettlement::AuthorityWidened { .. }));
    assert_eq!(journal.entries(), vec!["dispatch", "widened"]);
}

#[test]
fn missing_expiry_evidence_is_an_integrity_failure() {
    let expiry = AccessExpiry::default();
    assert_eq!(
        TokenSetValidity::until(&expiry, UNIX_EPOCH + Duration::from_secs(NOW), validity()),
        Err(BrokerMaterialError::IntegrityFailure)
    );
}

#[test]
fn a_zero_local_validity_bound_fails_closed() {
    let policy = ValidityPolicy::new(Duration::ZERO, Duration::from_secs(30));
    assert_eq!(
        TokenSetValidity::until(&unknown_expiry(), UNIX_EPOCH + Duration::from_secs(NOW), policy),
        Err(BrokerMaterialError::Internal)
    );
}

impl ReplySealer for FakeReplySealer {
    fn seal_reply(&self, plaintext: &[u8], _recipient: &RequesterXkey) -> Result<SealedCredentialReply, SealError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(SealedCredentialReply {
            xkey_sealed_reply: plaintext.to_vec(),
        })
    }
}

#[tokio::test]
async fn rejected_access_uses_a_newer_generation_without_refresh_and_never_releases_the_old_one() {
    let key = recipient_key();
    let mut access = request(recipient(&key.public_key()));
    access.credential_generation = 2;
    let current = SelectedCredential {
        bundle_generation: 2,
        seal_binding: seal_binding(2),
        ..selected()
    };
    let store = FakeStore::new(SecretMaterial::Plaintext(
        trogon_std::SecretString::new("c2VhbGVk").unwrap(),
    ));
    let sealer = FakeReplySealer::default();
    let material = StoredOAuthMaterial::new(
        FakeBindings { selected: current },
        store.clone(),
        FakeKeyPolicy::new(Vec::new()),
        FakeOpener::new(OpenedTokenSet {
            bundle_generation: 2,
            ..opened()
        }),
        FakeRecipients::new(&key),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );
    for rejected in [2, 1] {
        access.acceptance.purpose.get_or_insert_default().purpose = Some(acquisition_purpose::Purpose::Replacement(
            Box::new(ReplaceRejectedAccess {
                original_acquisition_ref: access.operation.acquisition_ref.clone(),
                rejected_credential_generation: rejected,
            }),
        ));
        let result = material.acquire(access.clone()).await;
        if rejected == 2 {
            assert_eq!(result.unwrap_err(), BrokerMaterialError::RefreshRequired);
            assert_eq!(sealer.calls(), 0);
            assert!(store.token_sets().is_empty());
        } else {
            assert_eq!(result.unwrap().access_metadata.credential_generation, 2);
            assert_eq!(sealer.calls(), 1);
            assert_eq!(store.token_sets(), vec![store_ref(3)]);
        }
    }
}

#[tokio::test]
async fn read_only_release_seals_the_exact_reply_and_checks_key_policy_around_every_await() {
    let key = recipient_key();
    let request = request(recipient(&key.public_key()));
    let sealer = FakeReplySealer::default();
    let policy = FakeKeyPolicy::new(Vec::new());
    let store = FakeStore::new(SecretMaterial::Plaintext(
        trogon_std::SecretString::new("c2VhbGVk").unwrap(),
    ));
    let material = StoredOAuthMaterial::new(
        FakeBindings { selected: selected() },
        store.clone(),
        policy.clone(),
        FakeOpener::new(opened()),
        FakeRecipients::new(&key),
        sealer.clone(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );

    let outcome = material.acquire(request).await.expect("material");
    assert_eq!(outcome.access_metadata.credential_generation, 1);
    assert_eq!(sealer.calls(), 1);
    assert_eq!(policy.calls(), 4);
    assert_eq!(store.token_sets(), vec![store_ref(3)]);
    let reply = CredentialReply::decode_from_slice(&outcome.sealed_reply.xkey_sealed_reply).unwrap();
    assert_eq!(
        reply.credential,
        Some(credential_reply::Credential::AccessCredential(b"access-1".to_vec()))
    );
    assert_eq!(reply.access_metadata.as_option(), Some(&outcome.access_metadata));
}

#[tokio::test]
async fn a_denied_key_before_the_store_read_emits_nothing() {
    let key = recipient_key();
    let request = request(recipient(&key.public_key()));
    let store = FakeStore::new(SecretMaterial::Plaintext(
        trogon_std::SecretString::new("c2VhbGVk").unwrap(),
    ));
    let opener = FakeOpener::new(opened());
    let material = StoredOAuthMaterial::new(
        FakeBindings { selected: selected() },
        store.clone(),
        FakeKeyPolicy::new(vec![KeyPolicyDecision::Denied]),
        opener.clone(),
        FakeRecipients::new(&key),
        FakeReplySealer::default(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );
    assert_eq!(
        material.acquire(request).await.unwrap_err(),
        BrokerMaterialError::KeyDenied
    );
    assert_eq!(*store.calls.lock().unwrap(), 0);
    assert_eq!(*opener.calls.lock().unwrap(), 0);
}

#[tokio::test]
async fn a_key_veto_after_the_store_read_stops_the_open() {
    let key = recipient_key();
    let request = request(recipient(&key.public_key()));
    let opener = FakeOpener::new(opened());
    let material = StoredOAuthMaterial::new(
        FakeBindings { selected: selected() },
        FakeStore::new(SecretMaterial::Plaintext(
            trogon_std::SecretString::new("c2VhbGVk").unwrap(),
        )),
        FakeKeyPolicy::new(vec![KeyPolicyDecision::Eligible, KeyPolicyDecision::Denied]),
        opener.clone(),
        FakeRecipients::new(&key),
        FakeReplySealer::default(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );
    assert_eq!(
        material.acquire(request).await.unwrap_err(),
        BrokerMaterialError::KeyDenied
    );
    assert_eq!(*opener.calls.lock().unwrap(), 0);
}

#[tokio::test]
async fn a_recipient_key_that_does_not_match_the_fingerprint_is_refused() {
    let key = recipient_key();
    let other = recipient_key();
    let request = request(recipient(&key.public_key()));
    let material = StoredOAuthMaterial::new(
        FakeBindings { selected: selected() },
        FakeStore::new(SecretMaterial::Plaintext(
            trogon_std::SecretString::new("c2VhbGVk").unwrap(),
        )),
        FakeKeyPolicy::new(Vec::new()),
        FakeOpener::new(opened()),
        FakeRecipients::new(&other),
        FakeReplySealer::default(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );
    assert_eq!(
        material.acquire(request).await.unwrap_err(),
        BrokerMaterialError::RecipientMismatch
    );
}

#[tokio::test]
async fn an_expired_access_token_requires_refresh_or_reconnect_based_on_refresh_material() {
    let key = recipient_key();
    let mut opened = opened();
    opened.access_expiry = AccessExpiry {
        evidence: Some(Evidence::ReportedExpiresAt(Box::new(
            buffa_types::google::protobuf::Timestamp {
                seconds: (NOW - 10) as i64,
                nanos: 0,
                ..Default::default()
            },
        ))),
    };
    let missing_refresh = OpenedTokenSet {
        refresh_token: None,
        ..opened.clone()
    };
    let expired_refresh = OpenedTokenSet {
        refresh_token_expires_at: Some(UNIX_EPOCH + Duration::from_secs(NOW)),
        ..opened.clone()
    };
    for (token_set, expected) in [
        (opened, BrokerMaterialError::RefreshRequired),
        (missing_refresh, BrokerMaterialError::ReconnectRequired),
        (expired_refresh, BrokerMaterialError::ReconnectRequired),
    ] {
        let material = StoredOAuthMaterial::new(
            FakeBindings { selected: selected() },
            FakeStore::new(SecretMaterial::Plaintext(
                trogon_std::SecretString::new("c2VhbGVk").unwrap(),
            )),
            FakeKeyPolicy::new(Vec::new()),
            FakeOpener::new(token_set),
            FakeRecipients::new(&key),
            FakeReplySealer::default(),
            FixedEpochClock::from_secs(NOW),
            validity(),
        );
        let request = request(recipient(&key.public_key()));
        assert_eq!(material.acquire(request).await.unwrap_err(), expected);
    }
}

#[tokio::test]
async fn an_unsettled_refresh_blocks_the_read() {
    let key = recipient_key();
    let request = request(recipient(&key.public_key()));
    let mut selected = selected();
    selected.unsettled_refresh = true;
    let material = StoredOAuthMaterial::new(
        FakeBindings { selected },
        FakeStore::new(SecretMaterial::Plaintext(
            trogon_std::SecretString::new("c2VhbGVk").unwrap(),
        )),
        FakeKeyPolicy::new(Vec::new()),
        FakeOpener::new(opened()),
        FakeRecipients::new(&key),
        FakeReplySealer::default(),
        FixedEpochClock::from_secs(NOW),
        validity(),
    );
    assert_eq!(
        material.acquire(request).await.unwrap_err(),
        BrokerMaterialError::Denied
    );
}

mod history_tests;
mod key_policy_tests;
mod openbao_recovery_tests;
mod recovery_tests;
