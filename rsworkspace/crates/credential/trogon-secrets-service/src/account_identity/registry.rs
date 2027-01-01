use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::time::SystemTime;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef, ProviderAccount, ProviderAccountClaimId, ProviderAccountFingerprint,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_exchange_proto::v1alpha1::{AccountIdentityReceipt, AttemptRef};

use super::framing::{IdentityFrameError, claim_id};
use super::keys::{AdmittedKeyRing, KeyError};
use super::scope::RegistryScope;
use crate::TenantAccount;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryStatus {
    Stable,
    Fenced,
    Quarantined,
    KeyCompromised,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalClaim {
    pub claim_id: ProviderAccountClaimId,
    pub fingerprint: ProviderAccountFingerprint,
    pub provider_account: ProviderAccount,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptRecord {
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub correlations: BTreeSet<String>,
    pub provider_account: ProviderAccount,
    pub claim_id: ProviderAccountClaimId,
    pub registry_epoch: u64,
    pub registry_revision: u64,
    pub valid_until: Timestamp,
}

/// The entire per-parent registry value. One CAS on this value is the atomic
/// decision that covers the canonical claim, the complete accepted-generation
/// alias batch and the attempt/stage receipt.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryImage {
    pub format_version: u8,
    pub tenant: String,
    pub project: String,
    pub revision: u64,
    pub epoch: u64,
    pub write_generation: u32,
    pub accepted_generations: BTreeSet<u32>,
    pub recovery_fence: u64,
    pub status: RegistryStatus,
    pub claims: BTreeMap<String, CanonicalClaim>,
    pub aliases: BTreeMap<String, String>,
    pub receipts: BTreeMap<String, ReceiptRecord>,
}

impl fmt::Debug for CanonicalClaim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CanonicalClaim")
            .field("claim_id", &self.claim_id.value)
            .field("fingerprint_generation", &self.fingerprint.generation)
            .field("provider_account", &"<redacted>")
            .finish()
    }
}

impl fmt::Debug for ReceiptRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReceiptRecord")
            .field("attempt_ref", &self.attempt_ref)
            .field("staged_bundle_ref", &self.staged_bundle_ref)
            .field("claim_id", &self.claim_id.value)
            .field("registry_epoch", &self.registry_epoch)
            .field("registry_revision", &self.registry_revision)
            .field("valid_until", &self.valid_until)
            .field("provider_account", &"<redacted>")
            .finish()
    }
}

impl fmt::Debug for RegistryImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryImage")
            .field("tenant", &self.tenant)
            .field("project", &self.project)
            .field("revision", &self.revision)
            .field("epoch", &self.epoch)
            .field("write_generation", &self.write_generation)
            .field("accepted_generations", &self.accepted_generations)
            .field("recovery_fence", &self.recovery_fence)
            .field("status", &self.status)
            .field("claims", &self.claims.len())
            .field("aliases", &self.aliases.len())
            .field("receipts", &self.receipts.len())
            .finish()
    }
}

impl RegistryImage {
    pub fn new(scope: &RegistryScope, admitted: &AdmittedKeyRing) -> Result<Self, RegistryError> {
        admitted.validate().map_err(|_| RegistryError::Invalid)?;
        Ok(Self {
            format_version: REGISTRY_FORMAT_VERSION,
            tenant: scope.tenant().as_str().to_owned(),
            project: scope.project().to_owned(),
            revision: 1,
            epoch: admitted.epoch,
            write_generation: admitted.write_generation,
            accepted_generations: admitted.accepted_generations.clone(),
            recovery_fence: admitted.recovery_fence,
            status: RegistryStatus::Stable,
            claims: BTreeMap::new(),
            aliases: BTreeMap::new(),
            receipts: BTreeMap::new(),
        })
    }

    pub fn scope(&self) -> Result<RegistryScope, RegistryError> {
        let tenant = TenantAccount::parse(&self.tenant).map_err(|_| RegistryError::Invalid)?;
        RegistryScope::new(tenant, self.project.clone()).map_err(|_| RegistryError::Invalid)
    }

    pub fn validate(&self) -> Result<(), RegistryError> {
        if self.format_version != REGISTRY_FORMAT_VERSION
            || self.revision == 0
            || self.epoch == 0
            || self.write_generation == 0
            || self.recovery_fence == 0
            || self.accepted_generations.is_empty()
            || self.accepted_generations.len() > 2
            || self.accepted_generations.contains(&0)
            || !self.accepted_generations.contains(&self.write_generation)
        {
            return Err(RegistryError::Invalid);
        }
        let _ = self.scope()?;
        for (id, claim) in &self.claims {
            if id != &claim.claim_id.value
                || id.is_empty()
                || claim.fingerprint.generation == 0
                || claim.fingerprint.value.len() != 32
            {
                return Err(RegistryError::Invalid);
            }
            if claim.provider_account.fingerprint.as_option() != Some(&claim.fingerprint) {
                return Err(RegistryError::Invalid);
            }
        }
        for (alias, claim_id) in &self.aliases {
            if alias_generation(alias).is_none() || !self.claims.contains_key(claim_id) {
                return Err(RegistryError::Invalid);
            }
        }
        for (key, receipt) in &self.receipts {
            if receipt.correlations.is_empty()
                || receipt.registry_epoch == 0
                || receipt.registry_revision == 0
                || receipt.registry_revision > self.revision
                || receipt_key(&receipt.attempt_ref, &receipt.staged_bundle_ref).map_err(|_| RegistryError::Invalid)?
                    != *key
            {
                return Err(RegistryError::Invalid);
            }
            let claim = self.claims.get(&receipt.claim_id.value).ok_or(RegistryError::Invalid)?;
            if receipt.provider_account != claim.provider_account
                || receipt.provider_account.fingerprint.as_option() != Some(&claim.fingerprint)
            {
                return Err(RegistryError::Invalid);
            }
        }
        Ok(())
    }

    pub fn validate_admitted(&self, admitted: &AdmittedKeyRing) -> Result<(), RegistryError> {
        self.validate()?;
        if self.epoch != admitted.epoch
            || self.write_generation != admitted.write_generation
            || self.accepted_generations != admitted.accepted_generations
            || self.recovery_fence != admitted.recovery_fence
        {
            return Err(RegistryError::Fenced);
        }
        match self.status {
            RegistryStatus::Stable => Ok(()),
            RegistryStatus::Fenced | RegistryStatus::Quarantined => Err(RegistryError::Fenced),
            RegistryStatus::KeyCompromised => Err(RegistryError::KeyCompromised),
        }?;
        let mut coverage = BTreeSet::new();
        for (alias, claim_id) in &self.aliases {
            if let Some(generation) = alias_generation(alias) {
                coverage.insert((generation, claim_id));
            }
        }
        for claim_id in self.claims.keys() {
            for generation in &self.accepted_generations {
                if !coverage.contains(&(*generation, claim_id)) {
                    return Err(RegistryError::Fenced);
                }
            }
        }
        Ok(())
    }
}

/// A registry image plus the protected store revision used for compare-and-swap.
#[derive(Clone, PartialEq)]
pub struct StoredRegistry {
    store_revision: u64,
    image: RegistryImage,
}

impl fmt::Debug for StoredRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredRegistry")
            .field("store_revision", &self.store_revision)
            .field("image", &self.image)
            .finish()
    }
}

impl StoredRegistry {
    pub fn new(store_revision: u64, image: RegistryImage) -> Self {
        Self { store_revision, image }
    }

    pub fn store_revision(&self) -> u64 {
        self.store_revision
    }

    pub fn image(&self) -> &RegistryImage {
        &self.image
    }

    pub fn into_image(self) -> RegistryImage {
        self.image
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RegistryStoreError {
    #[error("the account-identity registry does not exist")]
    NotFound,
    #[error("the account-identity registry changed concurrently")]
    Conflict,
    #[error("the account-identity registry is unavailable")]
    Unavailable,
    #[error("the account-identity registry value is invalid")]
    Invalid,
}

/// The atomic durable primitive. Every read is authoritative and every write
/// is compare-and-swap on the complete registry image.
pub trait AccountIdentityStore: Send + Sync + 'static {
    fn read(
        &self,
        scope: &RegistryScope,
    ) -> impl Future<Output = Result<Option<StoredRegistry>, RegistryStoreError>> + Send;

    fn create(
        &self,
        scope: &RegistryScope,
        image: RegistryImage,
    ) -> impl Future<Output = Result<StoredRegistry, RegistryStoreError>> + Send;

    fn compare_and_swap(
        &self,
        scope: &RegistryScope,
        expected_store_revision: u64,
        image: RegistryImage,
    ) -> impl Future<Output = Result<StoredRegistry, RegistryStoreError>> + Send;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RegistryError {
    #[error("the account-identity registry is not initialized")]
    NotFound,
    #[error("the account-identity registry changed concurrently")]
    Conflict,
    #[error("the account-identity registry is unavailable")]
    Unavailable,
    #[error("the account-identity registry is invalid")]
    Invalid,
    #[error("the account-identity registry is fenced")]
    Fenced,
    #[error("the account-identity key is compromised")]
    KeyCompromised,
    #[error("the account-identity registry failed an integrity check")]
    Integrity,
    #[error("the account-identity registry cannot make progress")]
    Exhausted,
}

impl From<RegistryStoreError> for RegistryError {
    fn from(error: RegistryStoreError) -> Self {
        match error {
            RegistryStoreError::NotFound => Self::NotFound,
            RegistryStoreError::Conflict => Self::Conflict,
            RegistryStoreError::Unavailable => Self::Unavailable,
            RegistryStoreError::Invalid => Self::Invalid,
        }
    }
}

impl From<IdentityFrameError> for RegistryError {
    fn from(_: IdentityFrameError) -> Self {
        Self::Invalid
    }
}

impl From<KeyError> for RegistryError {
    fn from(error: KeyError) -> Self {
        match error {
            KeyError::Compromised => Self::KeyCompromised,
            KeyError::Unavailable => Self::Unavailable,
            KeyError::Denied | KeyError::InvalidKeyRing | KeyError::MissingGeneration(_) => Self::Fenced,
            KeyError::DuplicateScope => Self::Invalid,
        }
    }
}

/// Everything a registry allocation needs after the probe's authenticated
/// boundary has been validated. No raw identity component is required here.
#[derive(Clone, PartialEq)]
pub struct RegistryAllocation {
    pub scope: RegistryScope,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub correlation_id: AuditCorrelationId,
    pub provider_account: ProviderAccount,
    pub aliases: BTreeMap<u32, [u8; 32]>,
    pub admitted: AdmittedKeyRing,
    pub valid_until: SystemTime,
    pub attempt_expires_at: SystemTime,
    pub now: SystemTime,
}

impl fmt::Debug for RegistryAllocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryAllocation")
            .field("scope", &self.scope)
            .field("attempt_ref", &self.attempt_ref)
            .field("staged_bundle_ref", &self.staged_bundle_ref)
            .field("correlation_id", &self.correlation_id)
            .field("provider_account", &"<redacted>")
            .field("alias_generations", &self.aliases.keys().collect::<Vec<_>>())
            .field("admitted", &self.admitted)
            .field("valid_until", &self.valid_until)
            .field("attempt_expires_at", &self.attempt_expires_at)
            .field("now", &self.now)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReceiptLookup {
    pub scope: RegistryScope,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub correlation_id: AuditCorrelationId,
    pub admitted: AdmittedKeyRing,
    pub attempt_expires_at: SystemTime,
    pub now: SystemTime,
}

/// Serializes canonical allocation, alias installation and receipt replay for
/// one tenant/custody-project.
#[derive(Clone, Debug)]
pub struct AccountIdentityRegistry<S> {
    store: S,
}

impl<S> AccountIdentityRegistry<S>
where
    S: AccountIdentityStore,
{
    pub fn new(store: S) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    /// Creates an empty registry only after the caller has reconciled any
    /// authoritative claim/receipt history and selected the recovery fence.
    /// This method does not provide that reconciliation.
    pub async fn initialize(
        &self,
        scope: &RegistryScope,
        admitted: &AdmittedKeyRing,
    ) -> Result<StoredRegistry, RegistryError> {
        let image = RegistryImage::new(scope, admitted)?;
        self.store.create(scope, image).await.map_err(RegistryError::from)
    }

    pub async fn load(&self, scope: &RegistryScope) -> Result<StoredRegistry, RegistryError> {
        self.store
            .read(scope)
            .await
            .map_err(RegistryError::from)?
            .ok_or(RegistryError::NotFound)
    }

    pub async fn allocate(&self, request: RegistryAllocation) -> Result<AccountIdentityReceipt, RegistryError> {
        if request.valid_until > request.attempt_expires_at {
            return Err(RegistryError::Invalid);
        }
        if request.attempt_expires_at <= request.now || request.valid_until <= request.now {
            return Err(RegistryError::Fenced);
        }
        for _ in 0..16 {
            let stored = self.load(&request.scope).await?;
            let mut image = stored.image().clone();
            image.validate_admitted(&request.admitted)?;
            let key = receipt_key(&request.attempt_ref, &request.staged_bundle_ref)?;
            let canonical = match resolve_canonical(
                &image,
                &request.aliases,
                &request.provider_account,
                request.admitted.write_generation,
            ) {
                Ok(Some(claim)) => {
                    if !same_provider_identity(&claim.provider_account, &request.provider_account) {
                        self.quarantine(&request.scope, &stored).await?;
                        return Err(RegistryError::Integrity);
                    }
                    claim
                }
                Ok(None) => {
                    match allocate_canonical(&image, &request.aliases, &request.admitted, &request.provider_account) {
                        Ok(claim) => claim,
                        Err(RegistryError::Integrity) => {
                            self.quarantine(&request.scope, &stored).await?;
                            return Err(RegistryError::Integrity);
                        }
                        Err(error) => return Err(error),
                    }
                }
                Err(RegistryError::Integrity) => {
                    self.quarantine(&request.scope, &stored).await?;
                    return Err(RegistryError::Integrity);
                }
                Err(error) => return Err(error),
            };
            if canonical.claim_id.value.is_empty() {
                return Err(RegistryError::Invalid);
            }
            if let Some(existing) = image.receipts.get(&key).cloned() {
                if existing.claim_id != canonical.claim_id || existing.provider_account != canonical.provider_account {
                    self.quarantine(&request.scope, &stored).await?;
                    return Err(RegistryError::Integrity);
                }
                if existing.registry_epoch != image.epoch {
                    return Err(RegistryError::Fenced);
                }
                let valid_until =
                    SystemTime::try_from(existing.valid_until.clone()).map_err(|_| RegistryError::Invalid)?;
                if valid_until > request.now {
                    if existing.correlations.contains(request.correlation_id.value.as_str()) {
                        return receipt_from_record(&existing, &stored);
                    }
                    let mut replay = existing.clone();
                    replay.correlations.insert(request.correlation_id.value.clone());
                    image.receipts.insert(key, replay);
                    image.revision = image.revision.checked_add(1).ok_or(RegistryError::Invalid)?;
                    match self
                        .store
                        .compare_and_swap(&request.scope, stored.store_revision(), image)
                        .await
                    {
                        Ok(_) => return receipt_from_record(&existing, &stored),
                        Err(RegistryStoreError::Conflict) => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
                if request.valid_until <= request.now {
                    return Err(RegistryError::Fenced);
                }
            }

            let receipt = ReceiptRecord {
                attempt_ref: request.attempt_ref.clone(),
                staged_bundle_ref: request.staged_bundle_ref.clone(),
                correlations: BTreeSet::from([request.correlation_id.value.clone()]),
                provider_account: canonical.provider_account.clone(),
                claim_id: canonical.claim_id.clone(),
                registry_epoch: image.epoch,
                registry_revision: image.revision.checked_add(1).ok_or(RegistryError::Invalid)?,
                valid_until: Timestamp::from(request.valid_until),
            };
            if let Err(RegistryError::Integrity) = install_aliases(&mut image, &canonical, &request.aliases) {
                self.quarantine(&request.scope, &stored).await?;
                return Err(RegistryError::Integrity);
            }
            image.claims.insert(canonical.claim_id.value.clone(), canonical.clone());
            image.receipts.insert(key, receipt.clone());
            image.revision = image.revision.checked_add(1).ok_or(RegistryError::Invalid)?;
            match self
                .store
                .compare_and_swap(&request.scope, stored.store_revision(), image)
                .await
            {
                Ok(stored) => return receipt_from_record(&receipt, &stored),
                Err(RegistryStoreError::Conflict) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(RegistryError::Exhausted)
    }

    pub async fn receipt(&self, lookup: ReceiptLookup) -> Result<Option<AccountIdentityReceipt>, RegistryError> {
        let stored = self.load(&lookup.scope).await?;
        let image = stored.image();
        image.validate_admitted(&lookup.admitted)?;
        let key = receipt_key(&lookup.attempt_ref, &lookup.staged_bundle_ref)?;
        let Some(record) = image.receipts.get(&key) else {
            return Ok(None);
        };
        if !record.correlations.contains(lookup.correlation_id.value.as_str()) {
            return Ok(None);
        }
        if record.registry_epoch < image.epoch {
            return Err(RegistryError::Fenced);
        }
        if record.registry_epoch > image.epoch || record.registry_revision == 0 {
            return Err(RegistryError::Integrity);
        }
        let valid_until = SystemTime::try_from(record.valid_until.clone()).map_err(|_| RegistryError::Invalid)?;
        if valid_until > lookup.attempt_expires_at {
            return Err(RegistryError::Integrity);
        }
        if valid_until <= lookup.now {
            return Ok(None);
        }
        let receipt = receipt_from_record(record, &stored)?;
        if receipt
            .attempt_ref
            .as_option()
            .and_then(|attempt| attempt.attempt.as_option())
            != Some(&lookup.attempt_ref)
            || receipt
                .attempt_ref
                .as_option()
                .and_then(|attempt| attempt.staged_bundle_ref.as_option())
                != Some(&lookup.staged_bundle_ref)
        {
            return Err(RegistryError::Integrity);
        }
        Ok(Some(receipt))
    }

    async fn quarantine(&self, scope: &RegistryScope, stored: &StoredRegistry) -> Result<(), RegistryError> {
        let mut image = stored.image().clone();
        image.status = RegistryStatus::Quarantined;
        for attempt in 0..8 {
            if attempt > 0 {
                let current = self.load(scope).await?;
                if current.image().status != RegistryStatus::Stable {
                    return Ok(());
                }
                image = current.image().clone();
                image.status = RegistryStatus::Quarantined;
                image.revision = image.revision.checked_add(1).ok_or(RegistryError::Invalid)?;
                match self
                    .store
                    .compare_and_swap(scope, current.store_revision(), image.clone())
                    .await
                {
                    Ok(_) => return Ok(()),
                    Err(RegistryStoreError::Conflict) => continue,
                    Err(error) => return Err(error.into()),
                }
            } else {
                image.revision = image.revision.checked_add(1).ok_or(RegistryError::Invalid)?;
                match self
                    .store
                    .compare_and_swap(scope, stored.store_revision(), image.clone())
                    .await
                {
                    Ok(_) => return Ok(()),
                    Err(RegistryStoreError::Conflict) => continue,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Err(RegistryError::Unavailable)
    }
}

fn resolve_canonical(
    image: &RegistryImage,
    aliases: &BTreeMap<u32, [u8; 32]>,
    provider_account: &ProviderAccount,
    write_generation: u32,
) -> Result<Option<CanonicalClaim>, RegistryError> {
    let mut found: Option<&CanonicalClaim> = None;
    for (generation, value) in aliases {
        let alias = claim_id(*generation, value)?;
        let Some(claim_id) = image.aliases.get(&alias) else {
            continue;
        };
        let claim = image.claims.get(claim_id).ok_or(RegistryError::Integrity)?;
        if claim.fingerprint.generation == *generation && claim.fingerprint.value.as_slice() != value {
            return Err(RegistryError::Integrity);
        }
        if claim.fingerprint.generation == write_generation
            && provider_account.fingerprint.as_option() != Some(&claim.fingerprint)
        {
            return Err(RegistryError::Integrity);
        }
        if !same_provider_identity(&claim.provider_account, provider_account) {
            return Err(RegistryError::Integrity);
        }
        if let Some(existing) = found
            && existing.claim_id != claim.claim_id
        {
            return Err(RegistryError::Integrity);
        }
        found = Some(claim);
    }
    Ok(found.cloned())
}

fn same_provider_identity(left: &ProviderAccount, right: &ProviderAccount) -> bool {
    left.subject_kind == right.subject_kind
        && left.account_id == right.account_id
        && left.organization_id == right.organization_id
        && left.workspace_id == right.workspace_id
        && left.installation_id == right.installation_id
}

fn alias_generation(alias: &str) -> Option<u32> {
    let rest = alias.strip_prefix('g')?;
    let (generation, _) = rest.split_once('_')?;
    if generation.starts_with('0') {
        return None;
    }
    generation.parse().ok().filter(|generation| *generation > 0)
}

fn allocate_canonical(
    image: &RegistryImage,
    aliases: &BTreeMap<u32, [u8; 32]>,
    admitted: &AdmittedKeyRing,
    provider_account: &ProviderAccount,
) -> Result<CanonicalClaim, RegistryError> {
    let value = aliases.get(&admitted.write_generation).ok_or(RegistryError::Fenced)?;
    let claim_id_string = claim_id(admitted.write_generation, value)?;
    let claim_id = ProviderAccountClaimId {
        value: claim_id_string.clone(),
    };
    if let Some(existing) = image.claims.get(&claim_id_string) {
        if existing.fingerprint.generation != admitted.write_generation
            || existing.fingerprint.value.as_slice() != value
            || !same_provider_identity(&existing.provider_account, provider_account)
        {
            return Err(RegistryError::Integrity);
        }
        return Ok(existing.clone());
    }
    if provider_account.fingerprint.as_option()
        != Some(&ProviderAccountFingerprint {
            value: value.to_vec(),
            generation: admitted.write_generation,
        })
    {
        return Err(RegistryError::Integrity);
    }
    Ok(CanonicalClaim {
        claim_id,
        fingerprint: ProviderAccountFingerprint {
            value: value.to_vec(),
            generation: admitted.write_generation,
        },
        provider_account: provider_account.clone(),
    })
}

fn install_aliases(
    image: &mut RegistryImage,
    canonical: &CanonicalClaim,
    aliases: &BTreeMap<u32, [u8; 32]>,
) -> Result<(), RegistryError> {
    for (generation, value) in aliases {
        let alias = claim_id(*generation, value)?;
        if let Some(existing) = image.aliases.get(&alias)
            && existing != &canonical.claim_id.value
        {
            return Err(RegistryError::Integrity);
        }
        image.aliases.insert(alias, canonical.claim_id.value.clone());
    }
    Ok(())
}

fn receipt_from_record(
    record: &ReceiptRecord,
    stored: &StoredRegistry,
) -> Result<AccountIdentityReceipt, RegistryError> {
    stored.image().validate()?;
    if record.registry_revision == 0 || record.registry_revision > stored.image().revision {
        return Err(RegistryError::Integrity);
    }
    let Some(claim) = stored.image().claims.get(&record.claim_id.value) else {
        return Err(RegistryError::Integrity);
    };
    if claim.claim_id != record.claim_id
        || claim.provider_account != record.provider_account
        || record.provider_account.fingerprint.as_option() != Some(&claim.fingerprint)
    {
        return Err(RegistryError::Integrity);
    }
    Ok(AccountIdentityReceipt {
        attempt_ref: MessageField::some(AttemptRef {
            attempt: MessageField::some(record.attempt_ref.clone()),
            staged_bundle_ref: MessageField::some(record.staged_bundle_ref.clone()),
        }),
        provider_account: MessageField::some(record.provider_account.clone()),
        claim_id: MessageField::some(record.claim_id.clone()),
        registry_epoch: record.registry_epoch,
        registry_revision: record.registry_revision,
        valid_until: MessageField::some(record.valid_until.clone()),
    })
}

pub(crate) fn receipt_key(
    attempt_ref: &AuthorizationAttemptRef,
    staged_bundle_ref: &SecretVersionRef,
) -> Result<String, RegistryError> {
    let attempt_id = attempt_ref.attempt_id.as_option().ok_or(RegistryError::Invalid)?;
    let project = attempt_ref
        .resource_parent
        .as_option()
        .and_then(|parent| parent.project_id.as_option())
        .ok_or(RegistryError::Invalid)?;
    let secret = staged_bundle_ref.secret.as_option().ok_or(RegistryError::Invalid)?;
    if staged_bundle_ref.version == 0 {
        return Err(RegistryError::Invalid);
    }
    let mut hash = Sha256::new();
    for part in [
        attempt_id.value.as_bytes(),
        project.value.as_bytes(),
        secret.id.as_bytes(),
        &staged_bundle_ref.version.to_be_bytes(),
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    Ok(URL_SAFE_NO_PAD.encode(hash.finalize()))
}

mod constants;
pub use constants::REGISTRY_FORMAT_VERSION;
