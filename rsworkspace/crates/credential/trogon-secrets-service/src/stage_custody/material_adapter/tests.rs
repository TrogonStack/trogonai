use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD;
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use nkeys::KeyPair;
use trogon_credential_domain::CredentialOwnerId;
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_key_management::{KeyPurpose, KeyRef, TenantId};
use trogon_secret_store::TokenSetId;
use trogon_std::SecretString;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId,
    CredentialResourceParent, GrantedAuthority, ProjectResourceParent, ProviderResourceRef, ProviderScope,
    ScopeEvidence, access_expiry, credential_resource_parent,
};
use trogonai_connections_proto::catalog::v1alpha1::ScopeOmission;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialPurpose, StageTokenBundle, TokenBundle};
use zeroize::Zeroizing;

use super::*;
use crate::authorization_code_custody::{ExchangeOperationId, StageAuthorizationCodeRequest};
use crate::broker_material::InMemoryLiveTokenSetOwnerStore;
use crate::broker_token_envelope::{
    KsmTokenSetEnvelope, TokenSetKeySelectionError, TokenSetKeySeries, TokenSetKeySeriesSource,
};
use crate::provider_grants::ProviderTokens;

const TENANT: &str = "tenant-node";

#[derive(Clone, Default)]
struct FakeStore {
    state: Arc<Mutex<FakeStoreState>>,
}

#[derive(Default)]
struct FakeStoreState {
    entries: BTreeMap<(TokenSetLocator, CredentialVersion), SecretMaterial>,
    creates: Vec<(TokenSetRef, TokenSetCreatePolicy)>,
    cas_calls: Vec<TokenSetRef>,
    destroy_calls: Vec<TokenSetRef>,
    get_calls: usize,
    create_outcome_unknown: bool,
    cas_outcome_unknown: bool,
}

impl FakeStore {
    fn insert(&self, credential: TokenSetRef, material: SecretMaterial) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .insert(store_key(&credential), material);
    }

    fn entries(&self) -> BTreeMap<(TokenSetLocator, CredentialVersion), SecretMaterial> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .clone()
    }

    fn create_count(&self) -> usize {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).creates.len()
    }

    fn get_calls(&self) -> usize {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).get_calls
    }
}

fn store_key(reference: &TokenSetRef) -> (TokenSetLocator, CredentialVersion) {
    (reference.locator().clone(), reference.version())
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
        if state.create_outcome_unknown {
            Err(TokenSetCreateError::OutcomeUnknown)
        } else {
            Ok(expected)
        }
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

impl SecretStoreTokenSetCompareAndSet for FakeStore {
    async fn compare_and_set_token_set(
        &self,
        expected: &TokenSetRef,
        value: SecretString,
        _correlation_id: &StoreAuditCorrelationId,
    ) -> Result<TokenSetRef, SecretStoreCasError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.cas_calls.push(expected.clone());
        if !state.entries.contains_key(&store_key(expected)) {
            return Err(SecretStoreCasError::VersionConflict);
        }
        let version =
            CredentialVersion::new(expected.version().get() + 1).map_err(|_| SecretStoreCasError::NotWritable)?;
        let successor = TokenSetRef::new(expected.locator().clone(), version);
        let key = store_key(&successor);
        if state.entries.contains_key(&key) {
            return Err(SecretStoreCasError::VersionConflict);
        }
        state.entries.insert(key, SecretMaterial::plaintext(value));
        if state.cas_outcome_unknown {
            Err(SecretStoreCasError::OutcomeUnknown)
        } else {
            Ok(successor)
        }
    }
}

impl SecretStoreCorrelatedStageDestroy for FakeStore {
    async fn destroy_staged_token_set(
        &self,
        token_set: &TokenSetRef,
        _reason: &SecretDestroyReason,
        correlation_id: &StoreAuditCorrelationId,
    ) -> Result<(), TokenSetStoreError> {
        assert_eq!(correlation_id, &store_correlation());
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.destroy_calls.push(token_set.clone());
        if !state.entries.contains_key(&store_key(token_set)) {
            return Err(TokenSetStoreError::Missing {
                token_set: token_set.clone(),
            });
        }
        state.entries.retain(|(locator, _), _| locator != token_set.locator());
        Ok(())
    }
}

#[derive(Clone)]
struct FixedKeySeries {
    key_ref: KeyRef,
}

impl TokenSetKeySeriesSource for FixedKeySeries {
    async fn select(
        &self,
        binding: &TokenSetSealBinding,
        generation: Option<std::num::NonZeroU32>,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<TokenSetKeySeries, TokenSetKeySelectionError> {
        let generation = generation
            .unwrap_or_else(|| std::num::NonZeroU32::new(1).expect("generation"))
            .get();
        TokenSetKeySeries::new(&binding.tenant_id, generation, self.key_ref.clone())
    }
}

fn envelope() -> KsmTokenSetEnvelope<FixedKeySeries, InMemoryKeyManagement> {
    let key_ref = KeyRef::new("token-set-key").expect("key ref");
    let keys = InMemoryKeyManagement::default();
    keys.install_key(
        key_ref.clone(),
        TenantId::new(TENANT).expect("tenant"),
        KeyPurpose::new("sealing").expect("purpose"),
        Zeroizing::new([7u8; 32]),
    )
    .expect("install key");
    KsmTokenSetEnvelope::new(FixedKeySeries { key_ref }, keys)
}

fn tenant() -> NodeId {
    NodeId {
        value: TENANT.to_owned(),
    }
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project-1".to_owned(),
        }),
    }
}

fn parent() -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project()))),
    }
}

fn attempt_id() -> AuthorizationAttemptId {
    AuthorizationAttemptId {
        value: "attempt-1".to_owned(),
    }
}

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(attempt_id()),
        resource_parent: MessageField::some(project()),
    }
}

fn connection_id() -> ConnectionId {
    ConnectionId {
        value: "connection-1".to_owned(),
    }
}

fn staged_store_ref() -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::staged(
            CredentialOwnerId::new("project-1").expect("owner"),
            TokenSetId::new(attempt_id().value).expect("attempt id"),
        ),
        CredentialVersion::initial(),
    )
}

fn live_store_ref(version: u64) -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::live(
            CredentialOwnerId::new("project-1").expect("owner"),
            TokenSetId::new(live_ref().id).expect("live ref"),
        ),
        CredentialVersion::new(version).expect("version"),
    )
}

fn staged_ref() -> SecretRef {
    super::super::staged_secret_ref_for_attempt(&attempt_id())
}

fn live_ref() -> SecretRef {
    super::super::live_secret_ref_for_connection(&project(), &connection_id())
}

fn caller_identity() -> StageCallerIdentity {
    let account = KeyPair::new_account().public_key();
    StageCallerIdentity {
        tenant: TenantAccount::parse(&account).expect("tenant account"),
        service: RuntimeServiceId::new("connections").expect("service"),
    }
}

fn audit_correlation() -> AuditCorrelationId {
    AuditCorrelationId {
        value: "audit-1".to_owned(),
    }
}

fn store_correlation() -> StoreAuditCorrelationId {
    StoreAuditCorrelationId::new("audit-1").expect("correlation")
}

fn write_context() -> StageWriteContext {
    StageWriteContext {
        tenant_id: tenant(),
        caller: caller_identity(),
        attempt_ref: attempt_ref(),
        connection_id: connection_id(),
        staged_store_ref: staged_store_ref(),
        expires_at: Timestamp {
            seconds: 2_000,
            nanos: 0,
            ..Default::default()
        },
        token_type: "Bearer".to_owned(),
        fence: 1,
        audit_correlation_id: audit_correlation(),
        store_correlation_id: store_correlation(),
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

fn request() -> StageAuthorizationCodeRequest {
    StageAuthorizationCodeRequest {
        attempt_ref: attempt_ref(),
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

#[derive(Clone, Default)]
struct FakeLifecycle {
    state: Arc<Mutex<FakeLifecycleState>>,
}

#[derive(Default)]
struct FakeLifecycleState {
    command: Option<StageTokenBundle>,
    metadata: Option<StagedBundleMetadata>,
    calls: Vec<String>,
    fail_after_metadata_write: bool,
}

impl FakeLifecycle {
    fn metadata(&self) -> Option<StagedBundleMetadata> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .metadata
            .clone()
    }

    fn calls(&self) -> Vec<String> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).calls.clone()
    }
}

impl StageMetadata for FakeLifecycle {
    async fn stage_token_bundle(&self, command: StageTokenBundle) -> Result<StageReceipt, StageError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.calls.push("metadata".to_owned());
        if let Some(existing) = &state.command {
            if existing != &command {
                return Err(StageError::Refused("different stage".to_owned()));
            }
            return Ok(StageReceipt {
                staged_bundle_ref: command
                    .bundle
                    .as_option()
                    .and_then(|bundle| bundle.secret_version_ref.as_option().cloned())
                    .unwrap_or_default(),
                stage_stream_revision: 1,
            });
        }
        let staged_bundle_ref = command
            .bundle
            .as_option()
            .and_then(|bundle| bundle.secret_version_ref.as_option().cloned())
            .unwrap_or_default();
        let metadata = StagedBundleMetadata {
            attempt_ref: command.attempt_ref.as_option().cloned().unwrap_or_default(),
            staged_bundle_ref: staged_bundle_ref.clone(),
            bundle: command.bundle.as_option().cloned().unwrap_or_default(),
            live_secret_ref: live_ref(),
            live_bundle_generation: 1,
        };
        state.command = Some(command);
        state.metadata = Some(metadata);
        if state.fail_after_metadata_write {
            Err(StageError::Unavailable("lost metadata acknowledgement".to_owned()))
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
        Ok(state
            .metadata
            .clone()
            .filter(|metadata| &metadata.attempt_ref == attempt_ref))
    }
}

fn promotion_context(target: LiveStoreTarget) -> StagePromotionContext {
    StagePromotionContext {
        tenant_id: tenant(),
        attempt_ref: attempt_ref(),
        staged_secret_ref: staged_ref(),
        staged_store_ref: staged_store_ref(),
        staged_bundle_generation: 1,
        live_secret_ref: live_ref(),
        live_bundle_generation: 7,
        authorization_generation: 3,
        live_store_target: target,
        token_type: "Bearer".to_owned(),
        issuer: "https://issuer.example".to_owned(),
        resource: Some("https://mcp.example".to_owned()),
        operation_id: "exchange-op-1".to_owned(),
        fence: 1,
        audit_correlation_id: audit_correlation(),
        store_correlation_id: store_correlation(),
    }
}

#[derive(Clone)]
struct FakePromotionContexts {
    promotion: StagePromotionContext,
    destroy: StageDestroyContext,
}

fn promotion_authority(
    context: FakePromotionContexts,
) -> StagePromotionAuthority<FakePromotionContexts, InMemoryLiveTokenSetOwnerStore> {
    StagePromotionAuthority::new(
        context,
        LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default()),
    )
}

impl StagePromotionContextSource for FakePromotionContexts {
    async fn promotion_context(
        &self,
        _request: &StageMaterialPromotion,
    ) -> Result<StagePromotionContext, StageMaterialAdapterError> {
        Ok(self.promotion.clone())
    }

    async fn destroy_context(
        &self,
        _staged_bundle_ref: &SecretVersionRef,
    ) -> Result<StageDestroyContext, StageMaterialAdapterError> {
        Ok(self.destroy.clone())
    }
}

fn staged_binding() -> TokenSetSealBinding {
    TokenSetSealBinding {
        tenant_id: tenant(),
        secret_ref: staged_ref(),
        purpose: CredentialPurpose::Staged,
        bundle_generation: 1,
    }
}

fn live_binding(generation: u64) -> TokenSetSealBinding {
    TokenSetSealBinding {
        tenant_id: tenant(),
        secret_ref: live_ref(),
        purpose: CredentialPurpose::Live,
        bundle_generation: generation,
    }
}

fn token_plaintext(access: &str, refresh: &str, generation: u64) -> TokenSetPlaintext {
    TokenSetPlaintext {
        access_token: SecretString::new(access).expect("access"),
        refresh_token: Some(SecretString::new(refresh).expect("refresh")),
        token_type: "Bearer".to_owned(),
        access_expiry: access_expiry(),
        refresh_token_expires_at: Some(UNIX_EPOCH + Duration::from_secs(4_000)),
        earliest_refresh_at: None,
        granted_scope: Some(vec!["read".to_owned(), "write".to_owned()]),
        issuer: "https://issuer.example".to_owned(),
        resource: Some("https://mcp.example".to_owned()),
        bundle_generation: generation,
        operation_id: "exchange-op-1".to_owned(),
        fence: 1,
    }
}

fn token_bundle() -> TokenBundle {
    TokenBundle {
        secret_version_ref: MessageField::some(SecretVersionRef {
            secret: MessageField::some(staged_ref()),
            version: 1,
        }),
        refresh_token_expires_at: MessageField::some(Timestamp {
            seconds: 4_000,
            nanos: 0,
            ..Default::default()
        }),
        granted_authority: MessageField::some(GrantedAuthority {
            scopes: vec![
                ProviderScope {
                    value: "read".to_owned(),
                },
                ProviderScope {
                    value: "write".to_owned(),
                },
            ],
            resource_refs: vec![ProviderResourceRef {
                value: "https://mcp.example".to_owned(),
            }],
            evidence: ScopeEvidence::ProviderReported.into(),
        }),
        access_expiry: MessageField::some(access_expiry()),
    }
}

fn promotion_request(
    bundle: TokenBundle,
    live_generation: u64,
    expected_live_version: Option<u64>,
) -> StageMaterialPromotion {
    StageMaterialPromotion {
        staged_bundle_ref: SecretVersionRef {
            secret: MessageField::some(staged_ref()),
            version: 1,
        },
        live_secret_ref: live_ref(),
        expected_live_version: expected_live_version.map(|version| SecretVersionRef {
            secret: MessageField::some(live_ref()),
            version,
        }),
        live_bundle_generation: live_generation,
        bundle,
    }
}

async fn seed_staged(store: &FakeStore, context: &StageWriteContext) {
    let sealed = envelope()
        .seal(
            &token_plaintext("access-token", "refresh-token", 1),
            &staged_binding(),
            &context.audit_correlation_id,
        )
        .await
        .expect("seal staged");
    store.insert(
        context.staged_store_ref.clone(),
        SecretMaterial::plaintext(SecretString::new(STANDARD.encode(sealed)).expect("stored")),
    );
}

#[tokio::test]
async fn stage_seals_and_creates_before_the_durable_metadata_ack() {
    let store = FakeStore::default();
    let lifecycle = FakeLifecycle::default();
    let context = write_context();
    let adapter = AuthorizationCodeStageAdapter::new(
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        lifecycle.clone(),
        context.clone(),
    );

    let staged = adapter.stage(request()).await.expect("stage");

    assert_eq!(staged.staged_secret_ref, staged_ref());
    assert!(staged.is_consistent());
    assert_eq!(lifecycle.calls(), vec!["metadata".to_owned()]);
    let stored = {
        let state = store.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(
            state.creates,
            vec![(context.staged_store_ref.clone(), TokenSetCreatePolicy::Staged)]
        );
        state
            .entries
            .get(&store_key(&context.staged_store_ref))
            .and_then(SecretMaterial::as_plaintext)
            .cloned()
            .expect("stored staged value")
    };
    assert!(!stored.as_str().contains("access-token"));

    let opened = envelope()
        .open(
            &STANDARD.decode(stored.as_str()).expect("base64"),
            &staged_binding(),
            &context.audit_correlation_id,
        )
        .await
        .expect("open staged");
    assert_eq!(opened.access_token.as_str(), "access-token");
    assert_eq!(opened.bundle_generation, 1);
    assert_eq!(opened.operation_id, "exchange-op-1");
    assert_eq!(lifecycle.metadata().expect("metadata").bundle, token_bundle());
}

#[tokio::test]
async fn stage_reconciles_an_existing_exact_store_write_without_creating_again() {
    let store = FakeStore::default();
    let context = write_context();
    let first = AuthorizationCodeStageAdapter::new(
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        FakeLifecycle::default(),
        context.clone(),
    );
    first.stage(request()).await.expect("first stage");
    assert_eq!(store.create_count(), 1);

    let lifecycle = FakeLifecycle::default();
    let retry = AuthorizationCodeStageAdapter::new(
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        lifecycle.clone(),
        context,
    );
    let staged = retry.stage(request()).await.expect("reconciled stage");

    assert_eq!(staged.staged_secret_ref, staged_ref());
    assert_eq!(store.create_count(), 1);
    assert!(lifecycle.metadata().is_some());
}

#[tokio::test]
async fn stage_refuses_to_overwrite_different_existing_material() {
    let store = FakeStore::default();
    let context = write_context();
    let sealed = envelope()
        .seal(
            &token_plaintext("other-access", "other-refresh", 1),
            &staged_binding(),
            &context.audit_correlation_id,
        )
        .await
        .expect("seal other");
    store.insert(
        context.staged_store_ref.clone(),
        SecretMaterial::plaintext(SecretString::new(STANDARD.encode(sealed)).expect("stored")),
    );
    let lifecycle = FakeLifecycle::default();
    let adapter = AuthorizationCodeStageAdapter::new(
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        lifecycle.clone(),
        context,
    );

    let result = adapter.stage(request()).await;

    assert!(matches!(result, Err(StageMaterialAdapterError::Conflict)));
    assert!(lifecycle.metadata().is_none());
    assert_eq!(store.create_count(), 0);
}

#[tokio::test]
async fn stage_reconciles_a_lost_metadata_acknowledgement() {
    let store = FakeStore::default();
    let lifecycle = FakeLifecycle::default();
    lifecycle
        .state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .fail_after_metadata_write = true;
    let adapter = AuthorizationCodeStageAdapter::new(
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        lifecycle.clone(),
        write_context(),
    );

    let staged = adapter.stage(request()).await.expect("reconciled ack");

    assert_eq!(staged.staged_secret_ref, staged_ref());
    assert!(lifecycle.calls().contains(&"read".to_owned()));
}

#[tokio::test]
async fn staged_recovery_reads_metadata_without_reading_token_material() {
    let store = FakeStore::default();
    let lifecycle = FakeLifecycle::default();
    let context = write_context();
    let command = StageTokenBundle {
        secret_ref: MessageField::some(staged_ref()),
        attempt_ref: MessageField::some(attempt_ref()),
        connection_id: MessageField::some(connection_id()),
        bundle: MessageField::some(token_bundle()),
        expires_at: MessageField::some(context.expires_at.clone()),
        resource_parent: MessageField::some(parent()),
    };
    lifecycle.stage_token_bundle(command).await.expect("seed metadata");
    let adapter =
        AuthorizationCodeStageAdapter::new(store.clone(), store.clone(), envelope(), envelope(), lifecycle, context);

    let staged = adapter
        .staged(&attempt_ref())
        .await
        .expect("metadata read")
        .expect("present");

    assert_eq!(staged.staged_secret_ref, staged_ref());
    assert_eq!(staged.bundle, token_bundle());
    assert_eq!(store.get_calls(), 0);
}

#[tokio::test]
async fn stage_refuses_a_store_locator_for_another_attempt_before_reading() {
    let store = FakeStore::default();
    let lifecycle = FakeLifecycle::default();
    let context = StageWriteContext {
        staged_store_ref: TokenSetRef::new(
            TokenSetLocator::staged(
                CredentialOwnerId::new("project-1").expect("owner"),
                TokenSetId::new("other-attempt").expect("attempt id"),
            ),
            CredentialVersion::initial(),
        ),
        ..write_context()
    };
    let adapter = AuthorizationCodeStageAdapter::new(
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        lifecycle.clone(),
        context,
    );

    assert!(matches!(
        adapter.stage(request()).await,
        Err(StageMaterialAdapterError::Context)
    ));
    assert_eq!(store.get_calls(), 0);
    assert_eq!(store.create_count(), 0);
    assert!(lifecycle.calls().is_empty());
}

#[tokio::test]
async fn fresh_promotion_reseals_from_staged_to_the_distinct_live_binding() {
    let store = FakeStore::default();
    let context = write_context();
    seed_staged(&store, &context).await;
    let request = promotion_request(token_bundle(), 7, None);
    let contexts = FakePromotionContexts {
        promotion: promotion_context(LiveStoreTarget::Create {
            expected: live_store_ref(1),
        }),
        destroy: StageDestroyContext {
            attempt_ref: attempt_ref(),
            staged_secret_ref: staged_ref(),
            staged_store_ref: context.staged_store_ref.clone(),
            store_correlation_id: store_correlation(),
        },
    };
    let adapter = StageMaterialAdapter::new(
        store.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        promotion_authority(contexts),
    );

    let promoted = adapter.promote(request).await.expect("promote");

    assert_eq!(promoted.live_bundle_ref.secret.as_option(), Some(&live_ref()));
    assert_eq!(promoted.live_bundle_ref.version, 1);
    let entries = store.entries();
    let live = entries
        .get(&store_key(&live_store_ref(1)))
        .and_then(SecretMaterial::as_plaintext)
        .expect("live value");
    let opened = envelope()
        .open(
            &STANDARD.decode(live.as_str()).expect("base64"),
            &live_binding(7),
            &audit_correlation(),
        )
        .await
        .expect("open live");
    assert_eq!(opened.access_token.as_str(), "access-token");
    assert_eq!(opened.bundle_generation, 7);
    assert_ne!(staged_binding().secret_ref, live_binding(7).secret_ref);
    assert_ne!(staged_binding().purpose, live_binding(7).purpose);
    assert!(
        envelope()
            .open(
                &STANDARD.decode(live.as_str()).expect("base64"),
                &TokenSetSealBinding {
                    bundle_generation: 7,
                    ..staged_binding()
                },
                &audit_correlation(),
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn promotion_refuses_a_conflicting_owner_before_writing_live_material() {
    let store = FakeStore::default();
    let context = write_context();
    seed_staged(&store, &context).await;
    let previous = TokenSetRef::new(
        TokenSetLocator::live(
            CredentialOwnerId::new("previous-owner").unwrap(),
            TokenSetId::new(live_ref().id).unwrap(),
        ),
        CredentialVersion::initial(),
    );
    let owners = LiveTokenSetOwnerRegistry::new(InMemoryLiveTokenSetOwnerStore::default());
    owners
        .reserve(LiveTokenSetOwnerReservation::new(tenant(), parent(), live_ref(), previous).unwrap())
        .await
        .unwrap();
    let contexts = FakePromotionContexts {
        promotion: promotion_context(LiveStoreTarget::Create {
            expected: live_store_ref(1),
        }),
        destroy: StageDestroyContext {
            attempt_ref: attempt_ref(),
            staged_secret_ref: staged_ref(),
            staged_store_ref: context.staged_store_ref,
            store_correlation_id: store_correlation(),
        },
    };
    let adapter = StageMaterialAdapter::new(
        store.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        StagePromotionAuthority::new(contexts, owners),
    );
    assert!(matches!(
        adapter.promote(promotion_request(token_bundle(), 7, None)).await,
        Err(StageError::Conflict)
    ));
    assert!(!store.entries().contains_key(&store_key(&live_store_ref(1))));
}

#[tokio::test]
async fn promotion_preserves_scopes_when_the_provider_uses_documented_omission() {
    let store = FakeStore::default();
    let context = write_context();
    let staging = AuthorizationCodeStageAdapter::new(
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        FakeLifecycle::default(),
        context.clone(),
    );
    let mut exchange = request();
    exchange.tokens.granted_scope = None;
    let staged = staging.stage(exchange).await.expect("stage the documented omission");
    assert_eq!(
        staged
            .bundle
            .granted_authority
            .as_option()
            .expect("authority")
            .evidence
            .as_known(),
        Some(ScopeEvidence::DocumentedOmission)
    );
    let material = StageMaterialAdapter::new(
        store.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        promotion_authority(FakePromotionContexts {
            promotion: promotion_context(LiveStoreTarget::Create {
                expected: live_store_ref(1),
            }),
            destroy: StageDestroyContext {
                attempt_ref: attempt_ref(),
                staged_secret_ref: staged_ref(),
                staged_store_ref: context.staged_store_ref,
                store_correlation_id: store_correlation(),
            },
        }),
    );

    let mut mismatched_evidence = staged.bundle.clone();
    mismatched_evidence
        .granted_authority
        .as_option_mut()
        .expect("authority")
        .evidence = ScopeEvidence::ProviderReported.into();
    assert_eq!(
        material.promote(promotion_request(mismatched_evidence, 7, None)).await,
        Err(StageError::Integrity)
    );
    assert_eq!(store.create_count(), 1);
    material
        .promote(promotion_request(staged.bundle, 7, None))
        .await
        .expect("promote the documented grant");

    let entries = store.entries();
    let sealed = entries
        .get(&store_key(&live_store_ref(1)))
        .and_then(SecretMaterial::as_plaintext)
        .expect("live envelope");
    let opened = envelope()
        .open(
            &STANDARD.decode(sealed.as_str()).expect("base64"),
            &live_binding(7),
            &audit_correlation(),
        )
        .await
        .expect("open the live envelope");
    assert_eq!(opened.granted_scope, Some(vec!["read".to_owned(), "write".to_owned()]));
}

#[tokio::test]
async fn reconnect_promotion_uses_cas_and_keeps_store_version_separate_from_bundle_generation() {
    let store = FakeStore::default();
    let context = write_context();
    seed_staged(&store, &context).await;
    store.insert(
        live_store_ref(3),
        SecretMaterial::plaintext(SecretString::new("previous-live").expect("previous")),
    );
    let mut contexts = FakePromotionContexts {
        promotion: promotion_context(LiveStoreTarget::CompareAndSet {
            expected: live_store_ref(3),
        }),
        destroy: StageDestroyContext {
            attempt_ref: attempt_ref(),
            staged_secret_ref: staged_ref(),
            staged_store_ref: context.staged_store_ref.clone(),
            store_correlation_id: store_correlation(),
        },
    };
    contexts.promotion.live_bundle_generation = 8;
    let adapter = StageMaterialAdapter::new(
        store.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        promotion_authority(contexts),
    );

    let promoted = adapter
        .promote(promotion_request(token_bundle(), 8, Some(3)))
        .await
        .expect("reconnect promote");

    assert_eq!(promoted.live_bundle_ref.version, 4);
    {
        let state = store.state.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(state.cas_calls, vec![live_store_ref(3)]);
    }
    let entries = store.entries();
    let live = entries
        .get(&store_key(&live_store_ref(4)))
        .and_then(SecretMaterial::as_plaintext)
        .expect("successor live value");
    let opened = envelope()
        .open(
            &STANDARD.decode(live.as_str()).expect("base64"),
            &live_binding(8),
            &audit_correlation(),
        )
        .await
        .expect("open successor");
    assert_eq!(opened.bundle_generation, 8);
}

#[tokio::test]
async fn reconnect_reconciles_a_lost_cas_acknowledgement_without_a_second_write() {
    let store = FakeStore::default();
    let context = write_context();
    seed_staged(&store, &context).await;
    store.insert(
        live_store_ref(3),
        SecretMaterial::plaintext(SecretString::new("previous-live").expect("previous")),
    );
    store
        .state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .cas_outcome_unknown = true;
    let mut contexts = FakePromotionContexts {
        promotion: promotion_context(LiveStoreTarget::CompareAndSet {
            expected: live_store_ref(3),
        }),
        destroy: StageDestroyContext {
            attempt_ref: attempt_ref(),
            staged_secret_ref: staged_ref(),
            staged_store_ref: context.staged_store_ref.clone(),
            store_correlation_id: store_correlation(),
        },
    };
    contexts.promotion.live_bundle_generation = 8;
    let adapter = StageMaterialAdapter::new(
        store.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        promotion_authority(contexts),
    );

    let promoted = adapter
        .promote(promotion_request(token_bundle(), 8, Some(3)))
        .await
        .expect("reconciled promotion");

    assert_eq!(promoted.live_bundle_ref.version, 4);
    assert_eq!(
        store
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cas_calls
            .len(),
        1
    );
}

#[tokio::test]
async fn promotion_refuses_an_unpinned_live_store_target_before_reading() {
    let other_secret = TokenSetRef::new(
        TokenSetLocator::live(
            CredentialOwnerId::new("project-1").expect("owner"),
            TokenSetId::new("other-live-secret").expect("secret id"),
        ),
        CredentialVersion::initial(),
    );
    let targets = [
        (LiveStoreTarget::Create { expected: other_secret }, None),
        (
            LiveStoreTarget::CompareAndSet {
                expected: live_store_ref(4),
            },
            Some(3),
        ),
    ];
    for (target, expected_version) in targets {
        let store = FakeStore::default();
        let contexts = FakePromotionContexts {
            promotion: promotion_context(target),
            destroy: StageDestroyContext {
                attempt_ref: attempt_ref(),
                staged_secret_ref: staged_ref(),
                staged_store_ref: staged_store_ref(),
                store_correlation_id: store_correlation(),
            },
        };
        let adapter = StageMaterialAdapter::new(
            store.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            envelope(),
            envelope(),
            promotion_authority(contexts),
        );

        let outcome = adapter
            .promote(promotion_request(token_bundle(), 7, expected_version))
            .await;
        assert!(matches!(outcome, Err(StageError::Invalid(_))));
        assert_eq!(store.get_calls(), 0);
        assert_eq!(store.create_count(), 0);
    }
}

#[tokio::test]
async fn destroy_uses_the_trusted_staged_store_reference_and_is_idempotent() {
    let store = FakeStore::default();
    let context = write_context();
    seed_staged(&store, &context).await;
    let contexts = FakePromotionContexts {
        promotion: promotion_context(LiveStoreTarget::Create {
            expected: live_store_ref(1),
        }),
        destroy: StageDestroyContext {
            attempt_ref: attempt_ref(),
            staged_secret_ref: staged_ref(),
            staged_store_ref: context.staged_store_ref.clone(),
            store_correlation_id: store_correlation(),
        },
    };
    let adapter = StageMaterialAdapter::new(
        store.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        envelope(),
        envelope(),
        promotion_authority(contexts),
    );
    let staged_bundle_ref = SecretVersionRef {
        secret: MessageField::some(staged_ref()),
        version: 1,
    };

    adapter.destroy(&staged_bundle_ref).await.expect("destroy staged");
    adapter.destroy(&staged_bundle_ref).await.expect("repeat destroy");

    assert_eq!(
        store.state.lock().unwrap_or_else(PoisonError::into_inner).destroy_calls,
        vec![context.staged_store_ref.clone(), context.staged_store_ref.clone()]
    );
}
