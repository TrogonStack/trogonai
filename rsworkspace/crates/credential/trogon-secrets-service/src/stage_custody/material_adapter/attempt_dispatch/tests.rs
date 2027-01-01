use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use nkeys::KeyPair;
use trogon_credential_domain::{
    AuditCorrelationId as StoreAuditCorrelationId, CredentialOwnerId, CredentialVersion, RuntimeServiceId,
};
use trogon_secret_store::{
    SecretMaterial, SecretStoreCreateTokenSet, SecretStoreTokenSetGet, TokenSetCreateError, TokenSetCreatePolicy,
    TokenSetId, TokenSetLocator, TokenSetRef, TokenSetStoreError,
};
use trogon_std::SecretString;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId,
    ProjectResourceParent, access_expiry,
};
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;
use trogonai_connections_proto::authorization_attempts::v1alpha1::{AuthorizationAttemptPhase, AuthorizationTarget};
use trogonai_connections_proto::catalog::v1alpha1::ScopeOmission;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::StageTokenBundle;

use super::*;
use crate::authorization_code_custody::{ExchangeOperationId, StageAuthorizationCodeRequest};
use crate::provider_grants::ProviderTokens;
use crate::stage_custody::material_adapter::StageWriteContext;
use crate::stage_custody::{StageReceipt, StagedBundleMetadata, staged_secret_ref_for_attempt};

const OWNER_A: &str = "custody-owner-a";
const OWNER_B: &str = "custody-owner-b";

fn tenant() -> NodeId {
    NodeId {
        value: "tenant-node".to_owned(),
    }
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project-1".to_owned(),
        }),
    }
}

fn attempt_id(value: &str) -> AuthorizationAttemptId {
    AuthorizationAttemptId {
        value: value.to_owned(),
    }
}

fn attempt_ref(value: &str) -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(attempt_id(value)),
        resource_parent: MessageField::some(project()),
    }
}

fn caller() -> StageCallerIdentity {
    StageCallerIdentity {
        tenant: TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant"),
        service: RuntimeServiceId::new("connections").expect("service"),
    }
}

fn other_caller() -> StageCallerIdentity {
    StageCallerIdentity {
        tenant: TenantAccount::parse(&KeyPair::new_account().public_key()).expect("other tenant"),
        service: RuntimeServiceId::new("connections").expect("service"),
    }
}

fn owner(value: &str) -> CredentialOwnerId {
    CredentialOwnerId::new(value).expect("owner")
}

fn audit(value: &str) -> AuditCorrelationId {
    AuditCorrelationId {
        value: value.to_owned(),
    }
}

fn store_audit(value: &str) -> StoreAuditCorrelationId {
    StoreAuditCorrelationId::new(value).expect("store audit")
}

fn assignment(
    caller: &StageCallerIdentity,
    attempt: &AuthorizationAttemptRef,
    owner_id: CredentialOwnerId,
) -> StagedStoreAssignment {
    StagedStoreAssignment {
        caller: caller.clone(),
        attempt_ref: attempt.clone(),
        owner_id,
    }
}

fn credential(
    caller: &StageCallerIdentity,
    attempt: &AuthorizationAttemptRef,
    token_type: &str,
    fence: u64,
    correlation: &str,
) -> StageCredentialContext {
    StageCredentialContext {
        caller: caller.clone(),
        attempt_ref: attempt.clone(),
        token_type: token_type.to_owned(),
        fence,
        audit_correlation_id: audit(correlation),
        store_correlation_id: store_audit(correlation),
    }
}

fn attempt(id: &str, connection: &str, expires_at: i64) -> AuthorizationAttempt {
    AuthorizationAttempt {
        attempt_id: attempt_id(id).into(),
        target: AuthorizationTarget {
            connection_id: ConnectionId {
                value: connection.to_owned(),
            }
            .into(),
            owner: Default::default(),
            connector_release: Default::default(),
            provider_app: Default::default(),
            reconnect: None.into(),
            resource_parent: project().into(),
            own_grant: None.into(),
        }
        .into(),
        request: Default::default(),
        callback: Default::default(),
        capsule_ref: Default::default(),
        expires_at: Timestamp {
            seconds: expires_at,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        phase: AuthorizationAttemptPhase::Exchanging.into(),
        exchange_origin: None.into(),
        captured: None.into(),
        authorization_generation: None,
        failure: None.into(),
        resource_parent: project().into(),
    }
}

fn access_expiry() -> AccessExpiry {
    AccessExpiry {
        evidence: Some(access_expiry::Evidence::ReportedExpiresAt(Box::new(Timestamp {
            seconds: 3_000,
            nanos: 0,
            ..Default::default()
        }))),
    }
}

fn request(attempt: &AuthorizationAttemptRef) -> StageAuthorizationCodeRequest {
    StageAuthorizationCodeRequest {
        attempt_ref: attempt.clone(),
        connector_release: Default::default(),
        provider_app: Default::default(),
        issuer: "https://issuer.example".to_owned(),
        resource: Some("https://mcp.example".to_owned()),
        requested_scopes: vec!["read".to_owned(), "write".to_owned()],
        required_scopes: vec!["read".to_owned()],
        scope_omission: ScopeOmission::GrantEqualsRequest,
        tokens: ProviderTokens {
            access_token: SecretString::new("access-token").expect("access"),
            refresh_token: Some(SecretString::new("refresh-token").expect("refresh")),
            access_expiry: access_expiry(),
            refresh_token_expires_at: Some(UNIX_EPOCH + Duration::from_secs(4_000)),
            earliest_refresh_at: None,
            granted_scope: Some(vec!["read".to_owned(), "write".to_owned()]),
            issued_token_type: None,
        },
        operation_id: ExchangeOperationId::new("exchange-op-1").expect("operation"),
    }
}

#[derive(Clone)]
struct FakeAttempts {
    expected_tenant: TenantAccount,
    attempts: BTreeMap<String, AuthorizationAttempt>,
    substitute: Option<AuthorizationAttempt>,
    calls: Arc<Mutex<Vec<(TenantAccount, AuthorizationAttemptRef)>>>,
}

impl FakeAttempts {
    fn new(expected_tenant: TenantAccount, attempts: impl IntoIterator<Item = AuthorizationAttempt>) -> Self {
        Self {
            expected_tenant,
            attempts: attempts
                .into_iter()
                .map(|attempt| {
                    let id = attempt
                        .attempt_id
                        .as_option()
                        .map(|id| id.value.clone())
                        .expect("attempt id");
                    (id, attempt)
                })
                .collect(),
            substitute: None,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl AttemptStageHistory for FakeAttempts {
    async fn attempt(
        &self,
        tenant: &TenantAccount,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<AuthorizationAttempt>, StageMaterialAdapterError> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((tenant.clone(), attempt_ref.clone()));
        if tenant != &self.expected_tenant {
            return Ok(None);
        }
        if let Some(substitute) = &self.substitute {
            return Ok(Some(substitute.clone()));
        }
        Ok(attempt_ref
            .attempt_id
            .as_option()
            .and_then(|id| self.attempts.get(&id.value).cloned()))
    }
}

#[derive(Clone, Default)]
struct FakeAssignments {
    assignments: BTreeMap<String, StagedStoreAssignment>,
    calls: Arc<Mutex<Vec<(StageCaller, AuthorizationAttemptRef)>>>,
}

impl FakeAssignments {
    fn insert(&mut self, id: &str, assignment: StagedStoreAssignment) {
        self.assignments.insert(id.to_owned(), assignment);
    }
}

impl StagedStoreAssignmentSource for FakeAssignments {
    async fn assignment(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<StagedStoreAssignment, StageMaterialAdapterError> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((caller.clone(), attempt_ref.clone()));
        attempt_ref
            .attempt_id
            .as_option()
            .and_then(|id| self.assignments.get(&id.value).cloned())
            .ok_or(StageMaterialAdapterError::Context)
    }
}

#[derive(Clone, Default)]
struct FakeCredentials {
    contexts: BTreeMap<String, StageCredentialContext>,
}

impl FakeCredentials {
    fn insert(&mut self, id: &str, context: StageCredentialContext) {
        self.contexts.insert(id.to_owned(), context);
    }
}

impl StageCredentialContextSource for FakeCredentials {
    async fn credential_context(
        &self,
        _caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<StageCredentialContext, StageMaterialAdapterError> {
        attempt_ref
            .attempt_id
            .as_option()
            .and_then(|id| self.contexts.get(&id.value).cloned())
            .ok_or(StageMaterialAdapterError::Context)
    }
}

#[derive(Clone, Default)]
struct FakeStore {
    state: Arc<Mutex<FakeStoreState>>,
}

#[derive(Default)]
struct FakeStoreState {
    entries: BTreeMap<(TokenSetLocator, CredentialVersion), SecretMaterial>,
    creates: Vec<(TokenSetRef, TokenSetCreatePolicy)>,
    get_calls: usize,
}

fn store_key(reference: &TokenSetRef) -> (TokenSetLocator, CredentialVersion) {
    (reference.locator().clone(), reference.version())
}

impl FakeStore {
    fn create_count(&self) -> usize {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).creates.len()
    }

    fn get_calls(&self) -> usize {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).get_calls
    }

    fn creates(&self) -> Vec<(TokenSetRef, TokenSetCreatePolicy)> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .creates
            .clone()
    }
}

impl SecretStoreCreateTokenSet for FakeStore {
    async fn create_token_set(
        &self,
        locator: &TokenSetLocator,
        value: SecretString,
        policy: TokenSetCreatePolicy,
        _correlation_id: &StoreAuditCorrelationId,
    ) -> Result<TokenSetRef, TokenSetCreateError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let expected = TokenSetRef::new(locator.clone(), CredentialVersion::initial());
        let key = store_key(&expected);
        if state.entries.contains_key(&key) {
            return Err(TokenSetCreateError::AlreadyExists);
        }
        state.creates.push((expected.clone(), policy));
        state.entries.insert(key, SecretMaterial::plaintext(value));
        Ok(expected)
    }
}

impl SecretStoreTokenSetGet for FakeStore {
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        _correlation_id: &StoreAuditCorrelationId,
    ) -> Result<SecretMaterial, TokenSetStoreError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.get_calls += 1;
        state
            .entries
            .get(&store_key(token_set))
            .cloned()
            .ok_or_else(|| TokenSetStoreError::Missing {
                token_set: token_set.clone(),
            })
    }
}

#[derive(Clone, Default)]
struct FakeEnvelope {
    state: Arc<Mutex<FakeEnvelopeState>>,
}

#[derive(Default)]
struct FakeEnvelopeState {
    seal_calls: usize,
    open_calls: usize,
    plaintexts: Vec<TokenSetPlaintext>,
}

impl FakeEnvelope {
    fn calls(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        (state.seal_calls, state.open_calls)
    }

    fn plaintexts(&self) -> Vec<TokenSetPlaintext> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .plaintexts
            .clone()
    }
}

impl TokenSetSealer for FakeEnvelope {
    async fn seal(
        &self,
        plaintext: &TokenSetPlaintext,
        _binding: &TokenSetSealBinding,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<Vec<u8>, TokenSetSealError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.seal_calls += 1;
        state.plaintexts.push(plaintext.clone());
        Ok(vec![1, 2, 3])
    }
}

impl TokenSetOpener for FakeEnvelope {
    async fn open(
        &self,
        _sealed: &[u8],
        _binding: &TokenSetSealBinding,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<OpenedTokenSet, TokenSetOpenError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.open_calls += 1;
        Ok(OpenedTokenSet {
            access_token: SecretString::new("access-token").expect("access"),
            refresh_token: Some(SecretString::new("refresh-token").expect("refresh")),
            access_expiry: access_expiry(),
            refresh_token_expires_at: Some(UNIX_EPOCH + Duration::from_secs(4_000)),
            earliest_refresh_at: None,
            granted_scope: Some(vec!["read".to_owned(), "write".to_owned()]),
            bundle_generation: 1,
            operation_id: "exchange-op-1".to_owned(),
            fence: 1,
        })
    }
}

#[derive(Clone, Default)]
struct FakeLifecycle {
    state: Arc<Mutex<FakeLifecycleState>>,
}

#[derive(Default)]
struct FakeLifecycleState {
    commands: BTreeMap<String, StageTokenBundle>,
    metadata: BTreeMap<String, StagedBundleMetadata>,
    calls: Vec<String>,
    lose_ack: bool,
}

impl FakeLifecycle {
    fn calls(&self) -> Vec<String> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).calls.clone()
    }

    fn metadata(&self, id: &str) -> Option<StagedBundleMetadata> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .metadata
            .get(id)
            .cloned()
    }

    fn set_metadata_version(&self, id: &str, version: u64) {
        if let Some(metadata) = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .metadata
            .get_mut(id)
        {
            metadata.staged_bundle_ref.version = version;
            if let Some(bundle_ref) = metadata.bundle.secret_version_ref.as_option().cloned() {
                metadata.bundle.secret_version_ref = MessageField::some(SecretVersionRef { version, ..bundle_ref });
            }
        }
    }
}

impl StageMetadata for FakeLifecycle {
    async fn stage_token_bundle(&self, command: StageTokenBundle) -> Result<StageReceipt, StageError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.calls.push("metadata".to_owned());
        let id = command
            .attempt_ref
            .as_option()
            .and_then(|attempt| attempt.attempt_id.as_option())
            .map(|attempt| attempt.value.clone())
            .unwrap_or_default();
        if let Some(existing) = state.commands.get(&id) {
            if existing != &command {
                return Err(StageError::Conflict);
            }
        } else {
            state.commands.insert(id.clone(), command.clone());
        }
        let staged_bundle_ref = command
            .bundle
            .as_option()
            .and_then(|bundle| bundle.secret_version_ref.as_option().cloned())
            .unwrap_or_default();
        state.metadata.insert(
            id,
            StagedBundleMetadata {
                attempt_ref: command.attempt_ref.as_option().cloned().unwrap_or_default(),
                staged_bundle_ref: staged_bundle_ref.clone(),
                bundle: command.bundle.as_option().cloned().unwrap_or_default(),
                live_secret_ref: SecretRef {
                    id: "live-ref".to_owned(),
                },
                live_bundle_generation: 1,
            },
        );
        if state.lose_ack {
            Err(StageError::Unavailable("lost acknowledgement".to_owned()))
        } else {
            Ok(StageReceipt {
                staged_bundle_ref,
                stage_stream_revision: 1,
            })
        }
    }

    async fn staged_metadata(
        &self,
        _caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<StagedBundleMetadata>, StageError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.calls.push("read".to_owned());
        Ok(attempt_ref
            .attempt_id
            .as_option()
            .and_then(|id| state.metadata.get(&id.value).cloned())
            .filter(|metadata| &metadata.attempt_ref == attempt_ref))
    }
}

struct Fixture {
    caller: StageCallerIdentity,
    attempts: FakeAttempts,
    assignments: FakeAssignments,
    credentials: FakeCredentials,
    store: FakeStore,
    envelope: FakeEnvelope,
    lifecycle: FakeLifecycle,
}

#[derive(Clone)]
struct FixedContexts(StageWriteContext);

impl StageWriteContextSource for FixedContexts {
    async fn write_context(
        &self,
        _caller: &StageCaller,
        _attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<StageWriteContext, StageMaterialAdapterError> {
        Ok(self.0.clone())
    }
}

impl Fixture {
    fn new(caller: StageCallerIdentity) -> Self {
        Self {
            attempts: FakeAttempts::new(caller.tenant.clone(), []),
            assignments: FakeAssignments::default(),
            credentials: FakeCredentials::default(),
            store: FakeStore::default(),
            envelope: FakeEnvelope::default(),
            lifecycle: FakeLifecycle::default(),
            caller,
        }
    }

    fn with_attempt(
        mut self,
        attempt: AuthorizationAttempt,
        owner_id: CredentialOwnerId,
        token_type: &str,
        fence: u64,
        correlation: &str,
    ) -> Self {
        let attempt_ref = AuthorizationAttemptRef {
            attempt_id: attempt.attempt_id.clone(),
            resource_parent: attempt.resource_parent.clone(),
        };
        let id = attempt
            .attempt_id
            .as_option()
            .map(|id| id.value.clone())
            .expect("attempt id");
        self.assignments
            .insert(&id, assignment(&self.caller, &attempt_ref, owner_id));
        self.credentials.insert(
            &id,
            credential(&self.caller, &attempt_ref, token_type, fence, correlation),
        );
        self.attempts.attempts.insert(id, attempt);
        self
    }

    fn dispatcher(
        &self,
    ) -> AuthorizationCodeStageDispatcher<
        HistoryStageWriteContextSource<FakeAttempts, FakeAssignments, FakeCredentials>,
        FakeStore,
        FakeStore,
        FakeEnvelope,
        FakeEnvelope,
        FakeLifecycle,
    > {
        let contexts = HistoryStageWriteContextSource::new(
            tenant(),
            self.attempts.clone(),
            self.assignments.clone(),
            self.credentials.clone(),
        );
        AuthorizationCodeStageDispatcher::new(
            contexts,
            self.caller.clone(),
            self.store.clone(),
            self.store.clone(),
            self.envelope.clone(),
            self.envelope.clone(),
            self.lifecycle.clone(),
        )
    }
}

fn staged_ref(id: &str, owner_id: CredentialOwnerId) -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::staged(owner_id, TokenSetId::new(id).expect("token set id")),
        CredentialVersion::initial(),
    )
}

#[tokio::test]
async fn per_attempt_dispatch_uses_real_history_and_owner_context() {
    let caller = caller();
    let fixture = Fixture::new(caller.clone())
        .with_attempt(
            attempt("attempt-a", "connection-a", 2_000),
            owner(OWNER_A),
            "Bearer-A",
            7,
            "audit-a",
        )
        .with_attempt(
            attempt("attempt-b", "connection-b", 3_000),
            owner(OWNER_B),
            "Bearer-B",
            9,
            "audit-b",
        );
    let dispatcher = fixture.dispatcher();

    let staged_a = dispatcher
        .stage(request(&attempt_ref("attempt-a")))
        .await
        .expect("stage a");
    let staged_b = dispatcher
        .stage(request(&attempt_ref("attempt-b")))
        .await
        .expect("stage b");

    assert_eq!(
        staged_a.staged_secret_ref,
        staged_secret_ref_for_attempt(&attempt_id("attempt-a"))
    );
    assert_eq!(
        staged_b.staged_secret_ref,
        staged_secret_ref_for_attempt(&attempt_id("attempt-b"))
    );
    let creates = fixture.store.creates();
    assert_eq!(creates.len(), 2);
    assert_eq!(creates[0].0, staged_ref("attempt-a", owner(OWNER_A)));
    assert_eq!(creates[0].1, TokenSetCreatePolicy::Staged);
    assert_eq!(creates[1].0, staged_ref("attempt-b", owner(OWNER_B)));
    assert_eq!(creates[1].1, TokenSetCreatePolicy::Staged);
    assert_eq!(fixture.store.get_calls(), 2);
    let metadata_a = fixture.lifecycle.metadata("attempt-a").expect("metadata a");
    let metadata_b = fixture.lifecycle.metadata("attempt-b").expect("metadata b");
    assert_eq!(metadata_a.attempt_ref, attempt_ref("attempt-a"));
    assert_eq!(metadata_b.attempt_ref, attempt_ref("attempt-b"));
    assert_eq!(
        metadata_a
            .bundle
            .access_expiry
            .as_option()
            .and_then(|expiry| expiry.evidence.as_ref()),
        access_expiry().evidence.as_ref()
    );
    assert_eq!(metadata_a.staged_bundle_ref.version, 1);
    assert_eq!(metadata_b.staged_bundle_ref.version, 1);
    let plaintexts = fixture.envelope.plaintexts();
    assert_eq!(plaintexts[0].token_type, "Bearer-A");
    assert_eq!(plaintexts[0].fence, 7);
    assert_eq!(plaintexts[1].token_type, "Bearer-B");
    assert_eq!(plaintexts[1].fence, 9);
    let calls = fixture
        .attempts
        .calls
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert!(calls.iter().all(|(tenant, _)| tenant == &caller.tenant));
}

#[tokio::test]
async fn wrong_history_attempt_is_denied_before_store_or_key_access() {
    let caller = caller();
    let mut fixture = Fixture::new(caller.clone()).with_attempt(
        attempt("attempt-a", "connection-a", 2_000),
        owner(OWNER_A),
        "Bearer",
        1,
        "audit-a",
    );
    fixture.attempts.substitute = Some(attempt("attempt-b", "connection-b", 3_000));
    fixture.assignments.insert(
        "attempt-a",
        assignment(&caller, &attempt_ref("attempt-b"), owner(OWNER_A)),
    );
    let dispatcher = fixture.dispatcher();

    let result = dispatcher.stage(request(&attempt_ref("attempt-a"))).await;

    assert!(matches!(result, Err(StageMaterialAdapterError::Context)));
    assert_eq!(fixture.store.create_count(), 0);
    assert_eq!(fixture.store.get_calls(), 0);
    assert_eq!(fixture.envelope.calls(), (0, 0));
    assert!(fixture.lifecycle.calls().is_empty());
}

#[tokio::test]
async fn wrong_assignment_attempt_is_denied_before_store_or_key_access() {
    let caller = caller();
    let mut fixture = Fixture::new(caller.clone()).with_attempt(
        attempt("attempt-a", "connection-a", 2_000),
        owner(OWNER_A),
        "Bearer",
        1,
        "audit-a",
    );
    fixture.assignments.insert(
        "attempt-a",
        assignment(&caller, &attempt_ref("attempt-b"), owner(OWNER_A)),
    );
    let dispatcher = fixture.dispatcher();

    let result = dispatcher.stage(request(&attempt_ref("attempt-a"))).await;

    assert!(matches!(result, Err(StageMaterialAdapterError::Context)));
    assert_eq!(fixture.store.create_count(), 0);
    assert_eq!(fixture.store.get_calls(), 0);
    assert_eq!(fixture.envelope.calls(), (0, 0));
    assert!(fixture.lifecycle.calls().is_empty());
}

#[tokio::test]
async fn wrong_credential_tenant_is_denied_before_store_or_key_access() {
    let caller = caller();
    let other = other_caller();
    let mut fixture = Fixture::new(caller.clone()).with_attempt(
        attempt("attempt-a", "connection-a", 2_000),
        owner(OWNER_A),
        "Bearer",
        1,
        "audit-a",
    );
    fixture.credentials.insert(
        "attempt-a",
        credential(&other, &attempt_ref("attempt-a"), "Bearer", 1, "audit-a"),
    );
    let dispatcher = fixture.dispatcher();

    let result = dispatcher.stage(request(&attempt_ref("attempt-a"))).await;

    assert!(matches!(result, Err(StageMaterialAdapterError::Context)));
    assert_eq!(fixture.store.create_count(), 0);
    assert_eq!(fixture.store.get_calls(), 0);
    assert_eq!(fixture.envelope.calls(), (0, 0));
    assert!(fixture.lifecycle.calls().is_empty());
}

#[tokio::test]
async fn stage_retry_reuses_the_existing_material_without_a_second_create() {
    let caller = caller();
    let fixture = Fixture::new(caller).with_attempt(
        attempt("attempt-a", "connection-a", 2_000),
        owner(OWNER_A),
        "Bearer",
        1,
        "audit-a",
    );
    let dispatcher = fixture.dispatcher();

    dispatcher
        .stage(request(&attempt_ref("attempt-a")))
        .await
        .expect("first stage");
    let staged = dispatcher
        .stage(request(&attempt_ref("attempt-a")))
        .await
        .expect("reconciled stage");

    assert_eq!(
        staged.staged_secret_ref,
        staged_secret_ref_for_attempt(&attempt_id("attempt-a"))
    );
    assert_eq!(fixture.store.create_count(), 1);
    assert_eq!(fixture.envelope.calls(), (1, 1));
}

#[tokio::test]
async fn lost_metadata_ack_reconciles_with_the_same_attempt_context() {
    let caller = caller();
    let fixture = Fixture::new(caller).with_attempt(
        attempt("attempt-a", "connection-a", 2_000),
        owner(OWNER_A),
        "Bearer",
        1,
        "audit-a",
    );
    fixture
        .lifecycle
        .state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .lose_ack = true;
    let dispatcher = fixture.dispatcher();

    let staged = dispatcher
        .stage(request(&attempt_ref("attempt-a")))
        .await
        .expect("reconciled metadata");

    assert_eq!(
        staged.staged_secret_ref,
        staged_secret_ref_for_attempt(&attempt_id("attempt-a"))
    );
    assert_eq!(
        fixture.lifecycle.calls(),
        vec!["metadata".to_owned(), "read".to_owned()]
    );
}

#[tokio::test]
async fn staged_recovery_reads_only_the_exact_attempt_metadata() {
    let caller = caller();
    let fixture = Fixture::new(caller)
        .with_attempt(
            attempt("attempt-a", "connection-a", 2_000),
            owner(OWNER_A),
            "Bearer",
            1,
            "audit-a",
        )
        .with_attempt(
            attempt("attempt-b", "connection-b", 3_000),
            owner(OWNER_B),
            "Bearer",
            1,
            "audit-b",
        );
    let dispatcher = fixture.dispatcher();
    dispatcher
        .stage(request(&attempt_ref("attempt-a")))
        .await
        .expect("stage a");
    dispatcher
        .stage(request(&attempt_ref("attempt-b")))
        .await
        .expect("stage b");
    let store_reads = fixture.store.get_calls();
    let key_calls = fixture.envelope.calls();

    let recovered = dispatcher
        .staged(&attempt_ref("attempt-b"))
        .await
        .expect("metadata read")
        .expect("present");

    assert_eq!(
        recovered.staged_secret_ref,
        staged_secret_ref_for_attempt(&attempt_id("attempt-b"))
    );
    assert_eq!(fixture.store.get_calls(), store_reads);
    assert_eq!(fixture.envelope.calls(), key_calls);
    assert_eq!(
        fixture.lifecycle.metadata("attempt-b").expect("metadata").bundle,
        recovered.bundle
    );
}

#[tokio::test]
async fn staged_missing_is_metadata_only_and_never_creates_material() {
    let caller = caller();
    let fixture = Fixture::new(caller).with_attempt(
        attempt("attempt-a", "connection-a", 2_000),
        owner(OWNER_A),
        "Bearer",
        1,
        "audit-a",
    );
    let dispatcher = fixture.dispatcher();

    let staged = dispatcher
        .staged(&attempt_ref("attempt-a"))
        .await
        .expect("metadata read");

    assert!(staged.is_none());
    assert_eq!(fixture.store.create_count(), 0);
    assert_eq!(fixture.store.get_calls(), 0);
    assert_eq!(fixture.envelope.calls(), (0, 0));
    assert_eq!(fixture.lifecycle.calls(), vec!["read".to_owned()]);
}

#[tokio::test]
async fn staged_context_mismatch_is_denied_before_metadata_or_store_access() {
    let caller = caller();
    let mut fixture = Fixture::new(caller.clone()).with_attempt(
        attempt("attempt-a", "connection-a", 2_000),
        owner(OWNER_A),
        "Bearer",
        1,
        "audit-a",
    );
    fixture.assignments.insert(
        "attempt-a",
        assignment(&caller, &attempt_ref("attempt-b"), owner(OWNER_A)),
    );
    let dispatcher = fixture.dispatcher();

    let result = dispatcher.staged(&attempt_ref("attempt-a")).await;

    assert!(matches!(result, Err(StageMaterialAdapterError::Context)));
    assert_eq!(fixture.store.get_calls(), 0);
    assert_eq!(fixture.envelope.calls(), (0, 0));
    assert!(fixture.lifecycle.calls().is_empty());
}

#[tokio::test]
async fn staged_version_mismatch_is_integrity_and_does_not_touch_store_or_keys() {
    let caller = caller();
    let fixture = Fixture::new(caller).with_attempt(
        attempt("attempt-a", "connection-a", 2_000),
        owner(OWNER_A),
        "Bearer",
        1,
        "audit-a",
    );
    let dispatcher = fixture.dispatcher();
    dispatcher
        .stage(request(&attempt_ref("attempt-a")))
        .await
        .expect("stage a");
    fixture.lifecycle.set_metadata_version("attempt-a", 2);
    let store_reads = fixture.store.get_calls();
    let key_calls = fixture.envelope.calls();

    let result = dispatcher.staged(&attempt_ref("attempt-a")).await;

    assert!(matches!(result, Err(StageMaterialAdapterError::Integrity)));
    assert_eq!(fixture.store.get_calls(), store_reads);
    assert_eq!(fixture.envelope.calls(), key_calls);
}

#[tokio::test]
async fn a_context_with_a_non_staged_version_is_denied_before_store_or_key_access() {
    let caller = caller();
    let context = StageWriteContext {
        tenant_id: tenant(),
        caller: caller.clone(),
        attempt_ref: attempt_ref("attempt-a"),
        connection_id: ConnectionId {
            value: "connection-a".to_owned(),
        },
        staged_store_ref: TokenSetRef::new(
            TokenSetLocator::staged(owner(OWNER_A), TokenSetId::new("attempt-a").expect("token set id")),
            CredentialVersion::new(2).expect("version"),
        ),
        expires_at: Timestamp {
            seconds: 2_000,
            nanos: 0,
            ..Default::default()
        },
        token_type: "Bearer".to_owned(),
        fence: 1,
        audit_correlation_id: audit("audit-a"),
        store_correlation_id: store_audit("audit-a"),
    };
    let store = FakeStore::default();
    let envelope = FakeEnvelope::default();
    let lifecycle = FakeLifecycle::default();
    let dispatcher = AuthorizationCodeStageDispatcher::new(
        FixedContexts(context),
        caller,
        store.clone(),
        store.clone(),
        envelope.clone(),
        envelope.clone(),
        lifecycle.clone(),
    );

    let stage = dispatcher.stage(request(&attempt_ref("attempt-a"))).await;
    let staged = dispatcher.staged(&attempt_ref("attempt-a")).await;

    assert!(matches!(stage, Err(StageMaterialAdapterError::Context)));
    assert!(matches!(staged, Err(StageMaterialAdapterError::Context)));
    assert_eq!(store.create_count(), 0);
    assert_eq!(store.get_calls(), 0);
    assert_eq!(envelope.calls(), (0, 0));
    assert!(lifecycle.calls().is_empty());
}
