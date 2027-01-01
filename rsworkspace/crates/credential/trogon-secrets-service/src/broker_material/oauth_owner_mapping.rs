//! Immutable protected owner mapping for live OAuth token sets.
//!
//! ADR 0095 stores a live token set at
//! `trogonai/{owner_id}/token-sets/<secret_ref>`. The `{owner_id}` is a
//! custody assignment, not a function of tenant, project, or `SecretRef`.
//! Stage promotion already receives the exact typed live `TokenSetRef` in
//! `StagePromotionContext::live_store_target`; this module records that
//! locator's owner before the live material write and resolves it later only
//! after the protected credential history proves the promotion.
//!
//! The record is immutable and write-once: a retry with the same owner is an
//! idempotent success, and a different owner is a conflict. It lives in a
//! custody-private protected store, never in the credential event or a
//! rebuildable projection. The exact live version is not frozen into the
//! record; the resolver requires the live history's `current_version` to equal
//! the requested `SecretVersionRef`, so the same owner remains valid across
//! refresh and reconnect versions.
//!
//! Ordering:
//!
//! 1. reserve the owner before the live material write;
//! 2. write the live token set and append `CredentialTokenSetPromoted`;
//! 3. resolve only when the live history has the exact secret version.
//!
//! A reservation without step 2 is inert, and a crash after step 2 cannot lose
//! the locator because step 1 is already durable.

use std::future::Future;

use async_nats::jetstream::{Context, kv, stream};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use trogon_credential_domain::{CredentialOwnerId, CredentialVersion};
use trogon_secret_store::{TokenSetId, TokenSetLocator, TokenSetRef};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CredentialResourceParent, credential_resource_parent,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::state::v1alpha1::Credential;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialKind, CredentialLifecycle, CredentialPurpose, credential_subject,
};

use super::oauth_binding::{OAuthStoreRefSource, TenantBoundSecretVersion};
use crate::broker::custody_admission::{CustodyCredentialHistory, ScopedCustodyCredentialHistory};
use crate::broker_credential_history::{CredentialHistoryStore, is_valid_secret_ref};

mod constants;

use constants::LIVE_TOKEN_SET_OWNER_SCHEMA_VERSION;

/// The custody identity of one live token set.
///
/// The key deliberately excludes the live store version. The owner is
/// immutable for the life of the live `SecretRef`; the exact version is proven
/// by the live credential history at resolution time.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveTokenSetOwnerKey {
    tenant_id: NodeId,
    resource_parent: CredentialResourceParent,
    secret_ref: SecretRef,
}

impl LiveTokenSetOwnerKey {
    /// Builds the key from the tenant, project and opaque live `SecretRef`.
    ///
    /// Live token sets are project-scoped. A platform parent, an empty tenant,
    /// or a malformed `SecretRef` is refused.
    pub fn new(
        tenant_id: NodeId,
        resource_parent: CredentialResourceParent,
        secret_ref: SecretRef,
    ) -> Result<Self, LiveTokenSetOwnerError> {
        if tenant_id.value.is_empty() || !is_valid_secret_ref(&secret_ref) {
            return Err(LiveTokenSetOwnerError::InvalidRequest);
        }
        match resource_parent.scope.as_ref() {
            Some(credential_resource_parent::Scope::Project(project))
                if project
                    .project_id
                    .as_option()
                    .is_some_and(|project_id| !project_id.value.is_empty()) => {}
            _ => return Err(LiveTokenSetOwnerError::InvalidRequest),
        }
        Ok(Self {
            tenant_id,
            resource_parent,
            secret_ref,
        })
    }

    pub fn tenant_id(&self) -> &NodeId {
        &self.tenant_id
    }

    pub fn resource_parent(&self) -> &CredentialResourceParent {
        &self.resource_parent
    }

    pub fn secret_ref(&self) -> &SecretRef {
        &self.secret_ref
    }

    fn project_id(&self) -> &str {
        match self.resource_parent.scope.as_ref() {
            Some(credential_resource_parent::Scope::Project(project)) => project
                .project_id
                .as_option()
                .map(|project_id| project_id.value.as_str())
                .unwrap_or_default(),
            _ => "",
        }
    }

    /// Stable, path-safe representation used by protected key/value stores.
    fn storage_suffix(&self) -> String {
        format!(
            "tenant.{}.project.{}.secret.{}",
            encode_key_part(&self.tenant_id.value),
            encode_key_part(self.project_id()),
            encode_key_part(&self.secret_ref.id),
        )
    }
}

fn encode_key_part(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(value.as_bytes())
}

/// The custody-assigned live token-set owner.
#[derive(Clone, Eq, PartialEq)]
pub struct LiveTokenSetOwner {
    owner_id: CredentialOwnerId,
    secret_ref: TokenSetId,
}

impl LiveTokenSetOwner {
    pub fn owner_id(&self) -> &CredentialOwnerId {
        &self.owner_id
    }

    pub fn token_set_id(&self) -> &TokenSetId {
        &self.secret_ref
    }

    /// The exact live locator, never a staged or legacy locator.
    pub fn locator(&self) -> TokenSetLocator {
        TokenSetLocator::live(self.owner_id.clone(), self.secret_ref.clone())
    }
}

impl std::fmt::Debug for LiveTokenSetOwner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveTokenSetOwner")
            .field("owner_id", &"[PRIVATE]")
            .field("secret_ref", &self.secret_ref)
            .finish()
    }
}

/// The exact live locator a promotion is about to write.
///
/// The owner is required by construction from the typed live `TokenSetRef`
/// supplied by the custody promotion context. It is never derived from the
/// tenant, project, or `SecretRef`.
#[derive(Clone, PartialEq)]
pub struct LiveTokenSetOwnerReservation {
    key: LiveTokenSetOwnerKey,
    live_store_ref: TokenSetRef,
}

impl LiveTokenSetOwnerReservation {
    pub fn new(
        tenant_id: NodeId,
        resource_parent: CredentialResourceParent,
        live_secret_ref: SecretRef,
        live_store_ref: TokenSetRef,
    ) -> Result<Self, LiveTokenSetOwnerError> {
        let key = LiveTokenSetOwnerKey::new(tenant_id, resource_parent, live_secret_ref)
            .map_err(|_| LiveTokenSetOwnerError::InvalidReservation)?;
        let TokenSetLocator::Live { secret_ref, .. } = live_store_ref.locator() else {
            return Err(LiveTokenSetOwnerError::InvalidReservation);
        };
        if secret_ref.as_str() != key.secret_ref().id || live_store_ref.version().get() == 0 {
            return Err(LiveTokenSetOwnerError::InvalidReservation);
        }
        Ok(Self { key, live_store_ref })
    }

    pub fn key(&self) -> &LiveTokenSetOwnerKey {
        &self.key
    }

    pub fn live_store_ref(&self) -> &TokenSetRef {
        &self.live_store_ref
    }

    /// The explicit custody owner carried by the live locator.
    pub fn owner_id(&self) -> &CredentialOwnerId {
        self.live_store_ref.locator().owner_id()
    }
}

impl std::fmt::Debug for LiveTokenSetOwnerReservation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveTokenSetOwnerReservation")
            .field("key", &self.key)
            .field("owner_id", &"[PRIVATE]")
            .field("live_version", &self.live_store_ref.version().get())
            .finish()
    }
}

/// Protected, immutable owner records.
///
/// Implementations must make `create` atomic. Creating the same key with the
/// same bytes is an idempotent success; creating it with different bytes must
/// fail with [`LiveTokenSetOwnerStoreError::Conflict`]. The store must be
/// custody-private and must not be a rebuildable projection bucket.
pub trait LiveTokenSetOwnerStore: Send + Sync {
    fn get(
        &self,
        key: &LiveTokenSetOwnerKey,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, LiveTokenSetOwnerStoreError>> + Send;

    fn create(
        &self,
        key: &LiveTokenSetOwnerKey,
        value: Vec<u8>,
    ) -> impl Future<Output = Result<(), LiveTokenSetOwnerStoreError>> + Send;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum LiveTokenSetOwnerStoreError {
    #[error("the protected live token-set owner store is unavailable")]
    Unavailable,
    #[error("the live token-set owner is already recorded with different content")]
    Conflict,
}

/// Why an owner reservation or resolution failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum LiveTokenSetOwnerError {
    #[error("the live token-set owner request is invalid")]
    InvalidRequest,
    #[error("the live token-set owner reservation is invalid")]
    InvalidReservation,
    #[error("the live token-set owner is not recorded")]
    NotRecorded,
    #[error("the live token-set owner record is malformed")]
    Malformed,
    #[error("the live token-set owner is already recorded with different content")]
    Conflict,
    #[error("the protected live token-set owner store is unavailable")]
    StoreUnavailable,
    #[error("the live token-set owner bucket does not retain durable ownership records")]
    UnsafeBucket,
    #[error("the live credential history is unavailable")]
    HistoryUnavailable,
    #[error("the live token set has not been promoted")]
    NotPromoted,
    #[error("the live credential history does not match the requested token-set version")]
    HistoryMismatch,
}

fn map_store_error(error: LiveTokenSetOwnerStoreError) -> LiveTokenSetOwnerError {
    match error {
        LiveTokenSetOwnerStoreError::Unavailable => LiveTokenSetOwnerError::StoreUnavailable,
        LiveTokenSetOwnerStoreError::Conflict => LiveTokenSetOwnerError::Conflict,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveTokenSetOwnerRecord {
    schema_version: u32,
    tenant_id: String,
    project_id: String,
    secret_ref: String,
    owner_id: String,
}

impl LiveTokenSetOwnerRecord {
    fn from_reservation(reservation: &LiveTokenSetOwnerReservation) -> Self {
        Self {
            schema_version: LIVE_TOKEN_SET_OWNER_SCHEMA_VERSION,
            tenant_id: reservation.key.tenant_id.value.clone(),
            project_id: reservation.key.project_id().to_owned(),
            secret_ref: reservation.key.secret_ref.id.clone(),
            owner_id: reservation.owner_id().as_str().to_owned(),
        }
    }

    fn encode(&self) -> Result<Vec<u8>, LiveTokenSetOwnerError> {
        serde_json::to_vec(self).map_err(|_| LiveTokenSetOwnerError::Malformed)
    }

    fn decode(key: &LiveTokenSetOwnerKey, bytes: &[u8]) -> Result<LiveTokenSetOwner, LiveTokenSetOwnerError> {
        let record: Self = serde_json::from_slice(bytes).map_err(|_| LiveTokenSetOwnerError::Malformed)?;
        if record.schema_version != LIVE_TOKEN_SET_OWNER_SCHEMA_VERSION
            || record.tenant_id != key.tenant_id.value
            || record.project_id != key.project_id()
            || record.secret_ref != key.secret_ref.id
        {
            return Err(LiveTokenSetOwnerError::Malformed);
        }
        let owner_id = CredentialOwnerId::new(&record.owner_id).map_err(|_| LiveTokenSetOwnerError::Malformed)?;
        let secret_ref = TokenSetId::new(&record.secret_ref).map_err(|_| LiveTokenSetOwnerError::Malformed)?;
        Ok(LiveTokenSetOwner { owner_id, secret_ref })
    }
}

/// Write-once capture of the owner selected at stage promotion.
#[derive(Clone)]
pub struct LiveTokenSetOwnerRegistry<S> {
    store: S,
}

impl<S> LiveTokenSetOwnerRegistry<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }
}

impl LiveTokenSetOwnerRegistry<KvLiveTokenSetOwnerStore> {
    /// Opens the owner-managed bucket used by promotion and material reads.
    pub async fn open(js: &Context, bucket: &str) -> Result<Self, LiveTokenSetOwnerError> {
        let store = js
            .get_key_value(bucket)
            .await
            .map_err(|_| LiveTokenSetOwnerError::StoreUnavailable)?;
        let config = &store.stream.cached_info().config;
        if config.storage != stream::StorageType::File
            || config.persist_mode == Some(stream::PersistenceMode::Async)
            || !config.max_age.is_zero()
            || config.allow_message_ttl
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || (config.max_messages > 0 || config.max_bytes > 0) && config.discard != stream::DiscardPolicy::New
        {
            return Err(LiveTokenSetOwnerError::UnsafeBucket);
        }
        Ok(Self::new(KvLiveTokenSetOwnerStore::new(store)))
    }

    /// Builds the material reader over the same owner registry used by promotion.
    pub fn resolver<S: Clone>(
        &self,
        history: &CredentialHistoryStore<S>,
    ) -> LiveTokenSetOwnerResolver<KvLiveTokenSetOwnerStore, ScopedCustodyCredentialHistory<S>> {
        LiveTokenSetOwnerResolver::new(
            self.clone(),
            ScopedCustodyCredentialHistory::new(history.inner().clone()),
        )
    }
}

impl<S> LiveTokenSetOwnerRegistry<S>
where
    S: LiveTokenSetOwnerStore,
{
    /// Records the exact live locator's owner before the material write.
    ///
    /// A retry with the same owner is a success. A different owner for the
    /// same tenant/project/secret is a conflict and must stop promotion before
    /// any live material is written.
    pub async fn reserve(
        &self,
        reservation: LiveTokenSetOwnerReservation,
    ) -> Result<LiveTokenSetOwner, LiveTokenSetOwnerError> {
        let record = LiveTokenSetOwnerRecord::from_reservation(&reservation);
        let value = record.encode()?;
        self.store
            .create(reservation.key(), value)
            .await
            .map_err(map_store_error)?;
        Ok(LiveTokenSetOwner {
            owner_id: reservation.owner_id().clone(),
            secret_ref: TokenSetId::new(&record.secret_ref).map_err(|_| LiveTokenSetOwnerError::Malformed)?,
        })
    }

    /// Loads the immutable owner record for `key`.
    pub async fn load(&self, key: &LiveTokenSetOwnerKey) -> Result<LiveTokenSetOwner, LiveTokenSetOwnerError> {
        let bytes = self
            .store
            .get(key)
            .await
            .map_err(map_store_error)?
            .ok_or(LiveTokenSetOwnerError::NotRecorded)?;
        LiveTokenSetOwnerRecord::decode(key, &bytes)
    }
}

/// Resolves `OAuthStoreRefSource` from the protected owner record and live
/// protected credential history in the requested custody project.
///
/// The resolver never trusts a reservation by itself. It returns a locator
/// only when the live history has the exact requested secret version, so a
/// pre-promotion reservation cannot expose material.
#[derive(Clone)]
pub struct LiveTokenSetOwnerResolver<S, H> {
    owners: LiveTokenSetOwnerRegistry<S>,
    history: H,
}

impl<S, H> LiveTokenSetOwnerResolver<S, H> {
    pub fn new(owners: LiveTokenSetOwnerRegistry<S>, history: H) -> Self {
        Self { owners, history }
    }
}

impl<S, H> LiveTokenSetOwnerResolver<S, H>
where
    S: LiveTokenSetOwnerStore,
    H: CustodyCredentialHistory,
{
    /// Resolves the exact live token-set version named by `request`.
    pub async fn resolve(&self, request: &TenantBoundSecretVersion) -> Result<TokenSetRef, LiveTokenSetOwnerError> {
        let secret_ref = request
            .secret_version
            .secret
            .as_option()
            .cloned()
            .ok_or(LiveTokenSetOwnerError::InvalidRequest)?;
        if request.secret_version.version == 0 {
            return Err(LiveTokenSetOwnerError::InvalidRequest);
        }
        let key = LiveTokenSetOwnerKey::new(
            request.tenant_id.clone(),
            request.resource_parent.clone(),
            secret_ref.clone(),
        )?;
        let owner = self.owners.load(&key).await?;
        let credential = self
            .history
            .load(&request.resource_parent, &secret_ref)
            .await
            .map_err(|_| LiveTokenSetOwnerError::HistoryUnavailable)?
            .ok_or(LiveTokenSetOwnerError::NotPromoted)?;
        verify_live_credential(&credential, request, &secret_ref)?;
        let version = CredentialVersion::new(request.secret_version.version)
            .map_err(|_| LiveTokenSetOwnerError::InvalidRequest)?;
        Ok(TokenSetRef::new(owner.locator(), version))
    }
}

impl<S, H> OAuthStoreRefSource for LiveTokenSetOwnerResolver<S, H>
where
    S: LiveTokenSetOwnerStore,
    H: CustodyCredentialHistory,
{
    type Error = LiveTokenSetOwnerError;

    async fn resolve(&self, request: &TenantBoundSecretVersion) -> Result<TokenSetRef, Self::Error> {
        LiveTokenSetOwnerResolver::resolve(self, request).await
    }
}

fn verify_live_credential(
    credential: &Credential,
    request: &TenantBoundSecretVersion,
    secret_ref: &SecretRef,
) -> Result<(), LiveTokenSetOwnerError> {
    let project = match request.resource_parent.scope.as_ref() {
        Some(credential_resource_parent::Scope::Project(project)) => project,
        _ => return Err(LiveTokenSetOwnerError::InvalidRequest),
    };
    let current = credential
        .current_version
        .as_option()
        .ok_or(LiveTokenSetOwnerError::HistoryMismatch)?;
    let bundle = credential
        .bundle
        .as_option()
        .ok_or(LiveTokenSetOwnerError::HistoryMismatch)?;
    let bundle_version = bundle
        .secret_version_ref
        .as_option()
        .ok_or(LiveTokenSetOwnerError::HistoryMismatch)?;
    let subject_matches = matches!(
        credential
            .subject
            .as_option()
            .and_then(|subject| subject.subject.as_ref()),
        Some(credential_subject::Subject::ConnectionRef(connection))
            if connection.resource_parent.as_option() == Some(project.as_ref())
                && connection
                    .connection_id
                    .as_option()
                    .is_some_and(|connection_id| !connection_id.value.is_empty())
    );
    if credential.secret_ref.as_option() != Some(secret_ref)
        || credential.resource_parent.as_option() != Some(&request.resource_parent)
        || credential.kind.as_known() != Some(CredentialKind::OauthTokenSet)
        || credential.purpose.as_known() != Some(CredentialPurpose::Live)
        || !matches!(
            credential.lifecycle.as_known(),
            Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable)
        )
        || current != &request.secret_version
        || current.secret.as_option() != Some(secret_ref)
        || current.version == 0
        || credential.bundle_generation.unwrap_or_default() == 0
        || bundle_version.secret.as_option() != Some(secret_ref)
        || bundle_version.version == 0
        || !subject_matches
    {
        return Err(LiveTokenSetOwnerError::HistoryMismatch);
    }
    Ok(())
}

/// JetStream KV-backed protected owner records.
///
/// The caller must supply a custody-private bucket that is not a rebuildable
/// projection. The service never creates the bucket and never derives an
/// owner from its name.
#[derive(Clone, Debug)]
pub struct KvLiveTokenSetOwnerStore {
    store: async_nats::jetstream::kv::Store,
    prefix: String,
}

impl KvLiveTokenSetOwnerStore {
    pub fn new(store: async_nats::jetstream::kv::Store) -> Self {
        Self {
            store,
            prefix: "oauth_token_set_owner.v1.".to_owned(),
        }
    }

    pub fn with_prefix(store: async_nats::jetstream::kv::Store, prefix: impl Into<String>) -> Self {
        Self {
            store,
            prefix: prefix.into(),
        }
    }

    fn key(&self, key: &LiveTokenSetOwnerKey) -> String {
        format!("{}{}", self.prefix, key.storage_suffix())
    }
}

impl LiveTokenSetOwnerStore for KvLiveTokenSetOwnerStore {
    async fn get(&self, key: &LiveTokenSetOwnerKey) -> Result<Option<Vec<u8>>, LiveTokenSetOwnerStoreError> {
        self.store
            .get(self.key(key))
            .await
            .map(|value| value.map(|bytes| bytes.to_vec()))
            .map_err(|_| LiveTokenSetOwnerStoreError::Unavailable)
    }

    async fn create(&self, key: &LiveTokenSetOwnerKey, value: Vec<u8>) -> Result<(), LiveTokenSetOwnerStoreError> {
        let key = self.key(key);
        // An explicit zero revision also refuses a tombstoned ownership entry.
        let error = match self.store.update(&key, value.clone().into(), 0).await {
            Ok(_) => return Ok(()),
            Err(error) => error,
        };
        match self.store.get(&key).await {
            Ok(Some(existing)) if existing.as_ref() == value.as_slice() => Ok(()),
            Ok(Some(_)) => Err(LiveTokenSetOwnerStoreError::Conflict),
            Ok(None) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                Err(LiveTokenSetOwnerStoreError::Conflict)
            }
            Ok(None) | Err(_) => Err(LiveTokenSetOwnerStoreError::Unavailable),
        }
    }
}

/// In-memory protected owner records for tests and the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug, Default)]
pub struct InMemoryLiveTokenSetOwnerStore {
    records: std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl InMemoryLiveTokenSetOwnerStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::BTreeMap<String, Vec<u8>>> {
        self.records.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl LiveTokenSetOwnerStore for InMemoryLiveTokenSetOwnerStore {
    async fn get(&self, key: &LiveTokenSetOwnerKey) -> Result<Option<Vec<u8>>, LiveTokenSetOwnerStoreError> {
        Ok(self.lock().get(&key.storage_suffix()).cloned())
    }

    async fn create(&self, key: &LiveTokenSetOwnerKey, value: Vec<u8>) -> Result<(), LiveTokenSetOwnerStoreError> {
        let key = key.storage_suffix();
        let mut records = self.lock();
        match records.get(&key) {
            Some(existing) if existing == &value => Ok(()),
            Some(_) => Err(LiveTokenSetOwnerStoreError::Conflict),
            None => {
                records.insert(key, value);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests;
