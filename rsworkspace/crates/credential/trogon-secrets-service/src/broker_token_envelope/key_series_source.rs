//! Production token-set key-series selection from key-custody state.
//!
//! A seal resolves the tenant's current default for the `sealing` purpose and
//! treats each accepted default in that stream as one key-history generation.
//! A customer-managed default adds the most recent platform-owned key in the
//! same history as the platform share. When no such platform key exists the
//! selection fails closed instead of inventing one.
//!
//! An open does not consult the current default or a synthetic generation
//! table. It authorizes the exact `KeyRef`s and generation the envelope stores,
//! in platform-then-customer order, against current custody facts. A tier or
//! KEK change therefore applies to the next seal without retargeting an old
//! envelope.

use std::error::Error;
use std::future::Future;
use std::num::NonZeroU32;

use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogon_key_custody::default_key::{DefaultKeyEvent, DefaultKeyRepository, default_key_stream_id};
use trogon_key_custody::{
    AdmissionView, AuthoritativeRegistrationReader, DefaultKeyRouter, DefaultKeyRoutingError, KeyCustodyProjection,
};
use trogon_key_management::{KeyAdmissionView, KeyOperationError, KeyPurpose, KeyRef, KeyUsage, TenantId};
use trogonai_proto::connections::types::v1alpha1::AuditCorrelationId;
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::platform::key_custody::v1alpha1 as pb;

use crate::broker_material::TokenSetSealBinding;

use super::key_series::{TokenSetKeySelectionError, TokenSetKeySeries, TokenSetKeySeriesSource};
use super::ksm::SEALING_PURPOSE;

/// Session leases must distinguish a mandatory key refusal from a malformed
/// envelope. Token-set callers retain the coarser selection error.
pub(crate) enum KeyCheckError {
    Selection(TokenSetKeySelectionError),
    KeyUseDenied,
}

impl From<TokenSetKeySelectionError> for KeyCheckError {
    fn from(error: TokenSetKeySelectionError) -> Self {
        Self::Selection(error)
    }
}

impl From<KeyCheckError> for TokenSetKeySelectionError {
    fn from(error: KeyCheckError) -> Self {
        match error {
            KeyCheckError::Selection(error) => error,
            KeyCheckError::KeyUseDenied => Self::Denied,
        }
    }
}

/// One accepted default key in a tenant's sealing key history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoricalKey {
    pub generation: NonZeroU32,
    pub key_ref: KeyRef,
}

/// The authoritative key history for one tenant and purpose.
pub trait TokenSetKeyHistory: Send + Sync {
    /// Error raised when the history cannot be read.
    type Error: Error + Send + Sync + 'static;

    /// Returns every accepted key in order, starting at generation 1.
    fn entries(
        &self,
        tenant: &TenantId,
        purpose: &KeyPurpose,
    ) -> impl Future<Output = Result<Vec<HistoricalKey>, Self::Error>> + Send;
}

/// Resolves the tenant's current default for a new envelope.
pub trait CurrentTokenSetKey: Send + Sync {
    /// Returns the current default, or `None` when no default has been set.
    fn current_key(
        &self,
        tenant: &TenantId,
        purpose: &KeyPurpose,
    ) -> impl Future<Output = Result<Option<KeyRef>, CurrentKeyError>> + Send;
}

/// Why the current default could not be resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurrentKeyError {
    Unavailable,
    Denied,
    Invalid,
}

impl<S, P, A> CurrentTokenSetKey for DefaultKeyRouter<S, P, A>
where
    S: StreamRead<str>,
    P: KeyCustodyProjection,
    A: AuthoritativeRegistrationReader,
{
    async fn current_key(&self, tenant: &TenantId, purpose: &KeyPurpose) -> Result<Option<KeyRef>, CurrentKeyError> {
        match self.resolve_for_new_envelope(tenant, purpose).await {
            Ok(routed) => Ok(Some(routed.key_ref)),
            Err(DefaultKeyRoutingError::NoDefaultKey) => Ok(None),
            Err(DefaultKeyRoutingError::Admission(
                KeyOperationError::KeyUseDenied(_)
                | KeyOperationError::BindingMismatch
                | KeyOperationError::UnsupportedCapability,
            )) => Err(CurrentKeyError::Denied),
            Err(DefaultKeyRoutingError::InvalidKeyRef | DefaultKeyRoutingError::BindingMismatch) => {
                Err(CurrentKeyError::Invalid)
            }
            Err(_) => Err(CurrentKeyError::Unavailable),
        }
    }
}

/// Who controls the registration behind a bound key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TenantKeyTier {
    /// A platform-owned registration: a managed or dedicated platform share.
    Platform,
    /// A tenant-owned registration: the customer share of a customer-managed
    /// generation.
    CustomerManaged,
}

/// Resolves a key's tier from its authoritative registration.
pub trait TenantKeyTierSource: Send + Sync {
    /// Returns the tier that owns `key`.
    fn tier(&self, key: &KeyRef) -> impl Future<Output = Result<TenantKeyTier, TenantKeyTierError>> + Send;
}

/// Reads the tenant's default-key stream as its sealing key history.
///
/// The stream is the same authoritative history `DefaultKeyRouter` uses for
/// new envelopes. Its ordinal is the only per-tenant key generation available
/// in this checkout; a missing or short history is an error, never a reason to
/// substitute the current key.
#[derive(Clone, Debug)]
pub struct DefaultKeyHistory<S> {
    store: S,
}

impl<S> DefaultKeyHistory<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }
}

impl<S> TokenSetKeyHistory for DefaultKeyHistory<S>
where
    S: StreamRead<str>,
{
    type Error = TokenSetKeyHistoryError<S::Error>;

    async fn entries(&self, tenant: &TenantId, purpose: &KeyPurpose) -> Result<Vec<HistoricalKey>, Self::Error> {
        let stream_id = default_key_stream_id(tenant.as_str(), purpose.as_str());
        let response = self
            .store
            .read_stream(ReadStreamRequest {
                stream_id: &stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(TokenSetKeyHistoryError::Read)?;
        let mut entries = Vec::new();
        for stored in &response.events {
            let Some(event) = stored.decode::<DefaultKeyEvent>()?.into_decoded() else {
                continue;
            };
            let Some(pb::default_key_event::Event::DefaultKeySet(set)) = event.as_proto().event.as_ref() else {
                continue;
            };
            let event_tenant = set
                .tenant
                .as_option()
                .map(|tenant| tenant.value.as_str())
                .unwrap_or_default();
            let event_purpose = set
                .purpose
                .as_option()
                .map(|purpose| purpose.value.as_str())
                .unwrap_or_default();
            let key_ref = set
                .key_ref
                .as_option()
                .map(|key_ref| key_ref.value.as_str())
                .unwrap_or_default();
            if event_tenant != tenant.as_str() || event_purpose != purpose.as_str() {
                return Err(TokenSetKeyHistoryError::Identity);
            }
            let key_ref = KeyRef::new(key_ref).map_err(|_| TokenSetKeyHistoryError::Identity)?;
            let generation = u32::try_from(entries.len() + 1)
                .ok()
                .and_then(NonZeroU32::new)
                .ok_or(TokenSetKeyHistoryError::GenerationOverflow)?;
            entries.push(HistoricalKey { generation, key_ref });
        }
        Ok(entries)
    }
}

/// Why the default-key history could not be read.
#[derive(Debug, thiserror::Error)]
pub enum TokenSetKeyHistoryError<ReadError: Error + 'static> {
    #[error("default-key history read failed: {0}")]
    Read(#[source] ReadError),
    #[error("default-key history decode failed: {0}")]
    Decode(#[from] trogon_decider::EventPayloadError<buffa::DecodeError>),
    #[error("default-key history contains a different tenant or purpose")]
    Identity,
    #[error("default-key history generation exceeds the supported range")]
    GenerationOverflow,
}

/// Resolves a key's tier from the projection and authoritative registration.
#[derive(Clone, Debug)]
pub struct KeyCustodyTier<P, A> {
    projection: P,
    authoritative: A,
}

impl<P, A> KeyCustodyTier<P, A> {
    pub fn new(projection: P, authoritative: A) -> Self {
        Self {
            projection,
            authoritative,
        }
    }
}

impl<P, A> TenantKeyTierSource for KeyCustodyTier<P, A>
where
    P: KeyCustodyProjection,
    A: AuthoritativeRegistrationReader,
{
    async fn tier(&self, key: &KeyRef) -> Result<TenantKeyTier, TenantKeyTierError> {
        let projected = self
            .projection
            .binding(key.as_str())
            .await
            .map_err(|_| TenantKeyTierError::Unavailable)?
            .ok_or(TenantKeyTierError::UnknownKey)?;
        if projected.key_ref != key.as_str() {
            return Err(TenantKeyTierError::Mismatch);
        }
        let registration = self
            .authoritative
            .registration(&projected.key_backend_id)
            .await
            .map_err(|_| TenantKeyTierError::Unavailable)?
            .ok_or(TenantKeyTierError::UnknownKey)?;
        if registration.key_backend_id != projected.key_backend_id {
            return Err(TenantKeyTierError::Mismatch);
        }
        match registration.tenant {
            None => Ok(TenantKeyTier::Platform),
            Some(tenant) if tenant == projected.tenant => Ok(TenantKeyTier::CustomerManaged),
            Some(_) => Err(TenantKeyTierError::Mismatch),
        }
    }
}

/// Why a key's tier could not be resolved.
#[derive(Debug, thiserror::Error)]
pub enum TenantKeyTierError {
    #[error("the key's custody facts are unavailable")]
    Unavailable,
    #[error("the key is not bound in custody")]
    UnknownKey,
    #[error("the key's custody facts disagree")]
    Mismatch,
}

/// Broker-facing [`TokenSetKeySeriesSource`] backed by key-custody state.
#[derive(Clone, Debug)]
pub struct KeyCustodyTokenSetKeySeries<C, H, T, V> {
    current: C,
    history: H,
    tiers: T,
    admission: V,
}

impl<C, H, T, V> KeyCustodyTokenSetKeySeries<C, H, T, V> {
    pub fn new(current: C, history: H, tiers: T, admission: V) -> Self {
        Self {
            current,
            history,
            tiers,
            admission,
        }
    }
}

impl<S, P, A>
    KeyCustodyTokenSetKeySeries<
        DefaultKeyRouter<S, P, A>,
        DefaultKeyHistory<S>,
        KeyCustodyTier<P, A>,
        AdmissionView<P, A>,
    >
where
    S: StreamRead<str> + Clone,
    P: KeyCustodyProjection + Clone,
    A: AuthoritativeRegistrationReader + Clone,
{
    /// Composes the source from the custody assembly's default-key repository
    /// and live admission view.
    pub fn from_custody(defaults: &DefaultKeyRepository<S>, admission: &AdmissionView<P, A>) -> Self {
        Self::new(
            DefaultKeyRouter::new(defaults.clone(), admission.clone()),
            DefaultKeyHistory::new(defaults.store().clone()),
            KeyCustodyTier::new(admission.projection().clone(), admission.authoritative().clone()),
            admission.clone(),
        )
    }
}

/// The production source wired from a custody assembly's default-key
/// repository and live admission view.
pub type CustodyTokenSetKeySeries<S, P, A> = KeyCustodyTokenSetKeySeries<
    DefaultKeyRouter<S, P, A>,
    DefaultKeyHistory<S>,
    KeyCustodyTier<P, A>,
    AdmissionView<P, A>,
>;

impl<C, H, T, V> KeyCustodyTokenSetKeySeries<C, H, T, V>
where
    C: CurrentTokenSetKey,
    H: TokenSetKeyHistory,
    T: TenantKeyTierSource,
    V: KeyAdmissionView,
{
    async fn select_current(
        &self,
        tenant: &TenantId,
        binding: &TokenSetSealBinding,
    ) -> Result<TokenSetKeySeries, TokenSetKeySelectionError> {
        let (generation, platform, customer) = self.resolve_current_keys(tenant).await?;
        let series = match customer {
            Some(customer) => {
                TokenSetKeySeries::customer_managed(&binding.tenant_id, generation.get(), platform, customer)?
            }
            None => TokenSetKeySeries::new(&binding.tenant_id, generation.get(), platform)?,
        };
        self.recheck_series(&series, tenant, KeyUsage::Wrap).await?;
        Ok(series)
    }

    /// Resolves the tenant's current sealing wrapping keys from the
    /// authoritative default aligned with history.
    ///
    /// Returns the history ordinal together with the platform share and, when
    /// the current default is customer-managed, the mandatory customer share.
    /// Callers that seal token sets keep the ordinal; Session sealers discard
    /// it and use their own series generation registry.
    async fn resolve_current_keys(
        &self,
        tenant: &TenantId,
    ) -> Result<(NonZeroU32, KeyRef, Option<KeyRef>), TokenSetKeySelectionError> {
        let purpose = sealing_purpose()?;
        let current_key = self.current.current_key(tenant, &purpose).await.map_err(map_current)?;
        let entries = self
            .history
            .entries(tenant, &purpose)
            .await
            .map_err(|_| TokenSetKeySelectionError::Unavailable)?;
        let current = entries.last().ok_or(TokenSetKeySelectionError::Unavailable)?;
        if current_key.as_ref() != Some(&current.key_ref) {
            return Err(TokenSetKeySelectionError::Unavailable);
        }
        match self.tiers.tier(&current.key_ref).await.map_err(map_tier_unavailable)? {
            TenantKeyTier::Platform => Ok((current.generation, current.key_ref.clone(), None)),
            TenantKeyTier::CustomerManaged => {
                let platform = self.platform_share(&entries, current.generation).await?;
                Ok((current.generation, platform.key_ref, Some(current.key_ref.clone())))
            }
        }
    }

    async fn select_stored(
        &self,
        tenant: &TenantId,
        binding: &TokenSetSealBinding,
        generation: NonZeroU32,
        stored_keys: &[KeyRef],
    ) -> Result<TokenSetKeySeries, TokenSetKeySelectionError> {
        let (platform, customer) = self.stored_tiers(stored_keys).await?;
        let series = match customer {
            Some(customer) => {
                TokenSetKeySeries::customer_managed(&binding.tenant_id, generation.get(), platform, customer)?
            }
            None => TokenSetKeySeries::new(&binding.tenant_id, generation.get(), platform)?,
        };
        self.recheck_series(&series, tenant, KeyUsage::Unwrap).await?;
        Ok(series)
    }

    /// Authorizes the wrapping keys a stored envelope names, platform share
    /// first and optional customer share second, for unwrapping by `tenant`.
    ///
    /// The returned keys keep the stored order. The current default is never
    /// consulted, so a later default or tier change does not retarget an
    /// existing envelope.
    pub async fn authorize_stored_keys(
        &self,
        tenant: &TenantId,
        stored_keys: &[KeyRef],
    ) -> Result<Vec<KeyRef>, TokenSetKeySelectionError> {
        self.check_stored_keys(tenant, stored_keys).await.map_err(Into::into)
    }

    pub(crate) async fn check_stored_keys(
        &self,
        tenant: &TenantId,
        stored_keys: &[KeyRef],
    ) -> Result<Vec<KeyRef>, KeyCheckError> {
        let (platform, customer) = self.stored_tiers(stored_keys).await?;
        let keys: Vec<KeyRef> = std::iter::once(platform).chain(customer).collect();
        self.recheck_keys(keys.iter(), tenant, KeyUsage::Unwrap).await?;
        Ok(keys)
    }

    /// Authorizes the wrapping keys for a new seal under `tenant`.
    ///
    /// Resolves the same authoritative default and history as a token-set
    /// seal: platform share first, mandatory customer share when the current
    /// default is customer-managed, then live Wrap admission for the sealing
    /// purpose. Returns only the ordered key refs; it does not expose the
    /// token-set history ordinal as a Session generation.
    pub async fn authorize_current_keys(&self, tenant: &TenantId) -> Result<Vec<KeyRef>, TokenSetKeySelectionError> {
        self.check_current_keys(tenant).await.map_err(Into::into)
    }

    pub(crate) async fn check_current_keys(&self, tenant: &TenantId) -> Result<Vec<KeyRef>, KeyCheckError> {
        let (_generation, platform, customer) =
            self.resolve_current_keys(tenant).await.map_err(|error| match error {
                TokenSetKeySelectionError::Denied => KeyCheckError::KeyUseDenied,
                other => KeyCheckError::Selection(other),
            })?;
        let keys: Vec<KeyRef> = std::iter::once(platform).chain(customer).collect();
        self.recheck_keys(keys.iter(), tenant, KeyUsage::Wrap).await?;
        Ok(keys)
    }

    async fn stored_tiers(
        &self,
        stored_keys: &[KeyRef],
    ) -> Result<(KeyRef, Option<KeyRef>), TokenSetKeySelectionError> {
        if stored_keys.is_empty() {
            return Err(TokenSetKeySelectionError::Invalid);
        }
        let mut platform = None;
        let mut customer = None;
        for (index, key) in stored_keys.iter().enumerate() {
            match (index, self.tiers.tier(key).await.map_err(map_tier_open)?) {
                (0, TenantKeyTier::Platform) => platform = Some(key.clone()),
                (1, TenantKeyTier::CustomerManaged) => customer = Some(key.clone()),
                (0, TenantKeyTier::CustomerManaged) => {
                    return Err(TokenSetKeySelectionError::Denied);
                }
                _ => return Err(TokenSetKeySelectionError::Invalid),
            }
        }
        Ok((platform.ok_or(TokenSetKeySelectionError::Denied)?, customer))
    }

    async fn select_historical(
        &self,
        tenant: &TenantId,
        binding: &TokenSetSealBinding,
        generation: NonZeroU32,
    ) -> Result<TokenSetKeySeries, TokenSetKeySelectionError> {
        let purpose = sealing_purpose()?;
        let entries = self
            .history
            .entries(tenant, &purpose)
            .await
            .map_err(|_| TokenSetKeySelectionError::Unavailable)?;
        let index = usize::try_from(generation.get()).map_err(|_| TokenSetKeySelectionError::UnknownGeneration)?;
        let entry = entries
            .get(
                index
                    .checked_sub(1)
                    .ok_or(TokenSetKeySelectionError::UnknownGeneration)?,
            )
            .ok_or(TokenSetKeySelectionError::UnknownGeneration)?;
        let series = match self.tiers.tier(&entry.key_ref).await.map_err(map_tier_open)? {
            TenantKeyTier::Platform => {
                TokenSetKeySeries::new(&binding.tenant_id, generation.get(), entry.key_ref.clone())?
            }
            TenantKeyTier::CustomerManaged => {
                let platform = self.platform_share(&entries, generation).await?;
                TokenSetKeySeries::customer_managed(
                    &binding.tenant_id,
                    generation.get(),
                    platform.key_ref,
                    entry.key_ref.clone(),
                )?
            }
        };
        self.recheck_series(&series, tenant, KeyUsage::Unwrap).await?;
        Ok(series)
    }

    async fn platform_share(
        &self,
        entries: &[HistoricalKey],
        generation: NonZeroU32,
    ) -> Result<HistoricalKey, TokenSetKeySelectionError> {
        let mut index = usize::try_from(generation.get()).map_err(|_| TokenSetKeySelectionError::UnknownGeneration)?;
        while index > 0 {
            let entry = entries
                .get(index - 1)
                .ok_or(TokenSetKeySelectionError::UnknownGeneration)?;
            if self.tiers.tier(&entry.key_ref).await.map_err(map_tier_unavailable)? == TenantKeyTier::Platform {
                return Ok(entry.clone());
            }
            index -= 1;
        }
        Err(TokenSetKeySelectionError::Unavailable)
    }

    async fn recheck_series(
        &self,
        series: &TokenSetKeySeries,
        tenant: &TenantId,
        usage: KeyUsage,
    ) -> Result<(), TokenSetKeySelectionError> {
        self.recheck_keys(series.wrapping_keys(), tenant, usage)
            .await
            .map_err(Into::into)
    }

    async fn recheck_keys<'a>(
        &self,
        keys: impl Iterator<Item = &'a KeyRef>,
        tenant: &TenantId,
        usage: KeyUsage,
    ) -> Result<(), KeyCheckError> {
        let purpose = sealing_purpose()?;
        for key in keys {
            let binding = self.admission.binding(key).await.map_err(map_admission)?;
            if binding.key_ref() != key {
                return Err(TokenSetKeySelectionError::Denied.into());
            }
            binding.authorize(tenant, &purpose, usage).map_err(map_admission)?;
        }
        Ok(())
    }
}

impl<C, H, T, V> TokenSetKeySeriesSource for KeyCustodyTokenSetKeySeries<C, H, T, V>
where
    C: CurrentTokenSetKey,
    H: TokenSetKeyHistory,
    T: TenantKeyTierSource,
    V: KeyAdmissionView,
{
    async fn select(
        &self,
        binding: &TokenSetSealBinding,
        generation: Option<NonZeroU32>,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<TokenSetKeySeries, TokenSetKeySelectionError> {
        let tenant = TenantId::new(binding.tenant_id.value.clone()).map_err(|_| TokenSetKeySelectionError::Invalid)?;
        match generation {
            Some(generation) => self.select_historical(&tenant, binding, generation).await,
            None => self.select_current(&tenant, binding).await,
        }
    }

    async fn select_stored(
        &self,
        binding: &TokenSetSealBinding,
        generation: NonZeroU32,
        stored_keys: &[KeyRef],
        _correlation_id: &AuditCorrelationId,
    ) -> Result<TokenSetKeySeries, TokenSetKeySelectionError> {
        let tenant = TenantId::new(binding.tenant_id.value.clone()).map_err(|_| TokenSetKeySelectionError::Invalid)?;
        self.select_stored(&tenant, binding, generation, stored_keys).await
    }

    async fn recheck(
        &self,
        series: &TokenSetKeySeries,
        tenant: &NodeId,
        usage: KeyUsage,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<(), TokenSetKeySelectionError> {
        let tenant = TenantId::new(tenant.value.clone()).map_err(|_| TokenSetKeySelectionError::Invalid)?;
        self.recheck_series(series, &tenant, usage).await
    }
}

fn sealing_purpose() -> Result<KeyPurpose, TokenSetKeySelectionError> {
    KeyPurpose::new(SEALING_PURPOSE).map_err(|_| TokenSetKeySelectionError::Invalid)
}

fn map_tier_unavailable(_error: TenantKeyTierError) -> TokenSetKeySelectionError {
    TokenSetKeySelectionError::Unavailable
}

fn map_current(error: CurrentKeyError) -> TokenSetKeySelectionError {
    match error {
        CurrentKeyError::Unavailable => TokenSetKeySelectionError::Unavailable,
        CurrentKeyError::Denied => TokenSetKeySelectionError::Denied,
        CurrentKeyError::Invalid => TokenSetKeySelectionError::Invalid,
    }
}

fn map_tier_open(error: TenantKeyTierError) -> TokenSetKeySelectionError {
    match error {
        TenantKeyTierError::UnknownKey | TenantKeyTierError::Mismatch => TokenSetKeySelectionError::Denied,
        TenantKeyTierError::Unavailable => TokenSetKeySelectionError::Unavailable,
    }
}

fn map_admission(error: KeyOperationError) -> KeyCheckError {
    match error {
        KeyOperationError::KeyUseDenied(_) => KeyCheckError::KeyUseDenied,
        KeyOperationError::BindingMismatch | KeyOperationError::UnsupportedCapability => {
            TokenSetKeySelectionError::Denied.into()
        }
        _ => TokenSetKeySelectionError::Unavailable.into(),
    }
}
