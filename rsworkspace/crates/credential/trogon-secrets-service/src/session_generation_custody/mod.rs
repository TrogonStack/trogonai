//! Authenticated Session generation custody and seal-lease issuance.
//!
//! The secrets service owns ADR 0083 Decision 4 for the trusted
//! `SESSION_EVENTS` series: live Wrap admission selects the exact ordered
//! wrapping keys for a new generation (platform first, mandatory customer
//! share when the current default is customer-managed), historical Unwrap
//! admission opens stored wraps without consulting the current default, and a
//! seal lease reserves units once in [`SessionGenerationRegistry`] before
//! reusing those wraps through [`KeyManagementSealing::lease_for_confirmed_seal`].
//!
//! ADR 0083 Decision 7: a mandatory `KeyUseDenied` publishes one versioned
//! invalidation for the trusted series before the refusal returns. A publish
//! failure fails closed and is never reported as a successful denial.

#[cfg(test)]
mod tests;

use std::error::Error;
use std::sync::Arc;

use trogon_key_custody::session_generation::{
    SessionGenerationCustody as SessionGenerationCustodyPort, SessionGenerationError, SessionGenerationRegistry,
};
use trogon_key_management::{
    KeyAdmissionView, KeyOperationError, KeyRef, TenantId as CustodyTenantId, UnwrapDek, WrapDek,
};
use trogon_sealing::{
    DataKeyRef, KeyManagementSealing, KeyManagementSealingError, LeaseForOpen, OpenLease, SealLease, SealingKeySet,
    SealingKeySource, SealingUnits, SeriesId, ShareWraps, StoreName,
};

use crate::broker_token_envelope::{
    CurrentTokenSetKey, KeyCheckError, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
    TokenSetKeySelectionError,
};
use crate::session_invalidation_publisher::{
    SessionInvalidationPublishError, SessionInvalidationPublisher, SessionInvalidationSink,
};

#[cfg(test)]
use crate::session_invalidation_publisher::NoSessionInvalidation;

const SESSION_EVENTS: &str = "SESSION_EVENTS";

/// Why Session generation custody or lease issuance refused a request.
#[derive(Debug, thiserror::Error)]
pub enum SessionGenerationCustodyError {
    #[error("only the trusted SESSION_EVENTS series is supported")]
    Series,
    #[error("the Session sealing keys are not authorized for this tenant")]
    Denied,
    #[error("the Session sealing key authority is unavailable")]
    Unavailable,
    #[error("the Session sealing key reference or wraps are invalid")]
    Invalid,
    #[error("the Session generation registry refused the request")]
    Registry(#[source] SessionGenerationError),
    #[error("the Session generation wraps could not be prepared")]
    Prepare(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the Session generation wraps could not be opened")]
    Open(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the Session sealing-key invalidation could not be published")]
    Invalidation(#[source] SessionInvalidationPublishError),
    /// Admission refused with KeyUseDenied. Converted to [`Self::Denied`] or
    /// [`Self::Invalidation`] after the publisher runs.
    #[error("a mandatory Session sealing key refused use")]
    MandatoryKeyUseDenied,
}

/// Trusted-series key source for the Key Management sealing adapter.
///
/// [`SealingKeySource::current_key`] fails closed: generation selection and
/// debit belong to [`SessionGenerationRegistry`], never to the KMS adapter's
/// seal path. Stored opens authorize the envelope's exact ordered keys.
#[derive(Clone, Debug)]
pub(crate) struct TrustedSessionKeys<K> {
    keys: K,
    tenant: CustodyTenantId,
    series: SeriesId,
}

impl<K> TrustedSessionKeys<K> {
    fn ensure_series(&self, series: &SeriesId) -> Result<(), SessionGenerationCustodyError> {
        if series != &self.series {
            return Err(SessionGenerationCustodyError::Series);
        }
        Ok(())
    }

    fn ensure_key_ref(&self, key_ref: &DataKeyRef) -> Result<(), SessionGenerationCustodyError> {
        self.ensure_series(key_ref.series_id())
    }
}

impl<C, H, T, V> SealingKeySource for TrustedSessionKeys<KeyCustodyTokenSetKeySeries<C, H, T, V>>
where
    C: CurrentTokenSetKey + 'static,
    H: TokenSetKeyHistory + 'static,
    T: TenantKeyTierSource + 'static,
    V: KeyAdmissionView + 'static,
{
    type Error = SessionGenerationCustodyError;

    async fn current_key(&self, series: &SeriesId, _units: SealingUnits) -> Result<SealingKeySet, Self::Error> {
        self.ensure_series(series)?;
        // Seal generation and debit are owned by the registry + confirmed-seal
        // path. Open-only KMS seal authority must never mint shares here.
        Err(SessionGenerationCustodyError::Denied)
    }

    async fn stored_key(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<SealingKeySet, Self::Error> {
        self.ensure_key_ref(key_ref)?;
        let stored = wraps
            .as_slice()
            .iter()
            .map(|wrap| KeyRef::new(wrap.kek_ref().as_str()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| SessionGenerationCustodyError::Invalid)?;
        let keys = self
            .keys
            .check_stored_keys(&self.tenant, &stored)
            .await
            .map_err(map_selection)?;
        if keys.len() != stored.len()
            || keys
                .iter()
                .zip(stored.iter())
                .any(|(authorized, named)| authorized != named)
        {
            return Err(SessionGenerationCustodyError::Denied);
        }
        SealingKeySet::new(key_ref.series_id().clone(), key_ref.generation(), keys)
            .map_err(|_| SessionGenerationCustodyError::Invalid)
    }
}

/// Secrets-service Session generation custody for one trusted `SESSION_EVENTS` series.
///
/// Construction fixes the tenant and series. Seal preparation uses live
/// [`KeyCustodyTokenSetKeySeries::authorize_current_keys`]; verification and
/// confirmed-seal reuse open through the existing KMS lease path after
/// independent historical [`KeyCustodyTokenSetKeySeries::authorize_stored_keys`].
/// Production construction requires a [`SessionInvalidationPublisher`] so mandatory
/// [`KeyUseDenied`](trogon_key_management::KeyOperationError::KeyUseDenied)
/// outcomes publish before the refusal returns.
#[derive(Clone)]
pub struct SessionGenerationCustody<K, M> {
    sealing: KeyManagementSealing<TrustedSessionKeys<K>, M>,
    invalidations: SessionInvalidationSink,
}

impl<K: std::fmt::Debug, M: std::fmt::Debug> std::fmt::Debug for SessionGenerationCustody<K, M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionGenerationCustody")
            .field("sealing", &self.sealing)
            .field("invalidations", &"SessionInvalidationSink")
            .finish()
    }
}

impl<C, H, T, V, M> SessionGenerationCustody<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>
where
    C: CurrentTokenSetKey + 'static,
    H: TokenSetKeyHistory + 'static,
    T: TenantKeyTierSource + 'static,
    V: KeyAdmissionView + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
{
    /// Binds custody to one trusted tenant and `SESSION_EVENTS` series with a
    /// production Session invalidation publisher for mandatory denials.
    pub fn new(
        keys: KeyCustodyTokenSetKeySeries<C, H, T, V>,
        kms: M,
        tenant: CustodyTenantId,
        series: SeriesId,
        invalidations: SessionInvalidationPublisher,
    ) -> Result<Self, SessionGenerationCustodyError> {
        Self::with_invalidations(keys, kms, tenant, series, Arc::new(invalidations))
    }

    /// Test fixture constructor that skips invalidation publication.
    #[cfg(test)]
    pub(crate) fn new_for_test(
        keys: KeyCustodyTokenSetKeySeries<C, H, T, V>,
        kms: M,
        tenant: CustodyTenantId,
        series: SeriesId,
    ) -> Result<Self, SessionGenerationCustodyError> {
        Self::with_invalidations(keys, kms, tenant, series, Arc::new(NoSessionInvalidation))
    }

    /// Binds custody with a Session invalidation publisher for mandatory denials.
    fn with_invalidations(
        keys: KeyCustodyTokenSetKeySeries<C, H, T, V>,
        kms: M,
        tenant: CustodyTenantId,
        series: SeriesId,
        invalidations: SessionInvalidationSink,
    ) -> Result<Self, SessionGenerationCustodyError> {
        if !matches!(series.store(), StoreName::Stream(stream) if stream.as_str() == SESSION_EVENTS) {
            return Err(SessionGenerationCustodyError::Series);
        }
        if series.tenant().as_str() != tenant.as_str()
            || !nkeys::KeyPair::from_public_key(tenant.as_str())
                .is_ok_and(|key| key.key_pair_type() == nkeys::KeyPairType::Account)
        {
            return Err(SessionGenerationCustodyError::Series);
        }
        Ok(Self {
            sealing: KeyManagementSealing::new(TrustedSessionKeys { keys, tenant, series }, kms),
            invalidations,
        })
    }

    pub fn series(&self) -> &SeriesId {
        &self.sealing.source().series
    }

    pub fn tenant(&self) -> &CustodyTenantId {
        &self.sealing.source().tenant
    }

    /// Privileged provisioning for a new sealed-from-creation series.
    pub async fn initialize(&self, registry: &SessionGenerationRegistry) -> Result<(), SessionGenerationCustodyError> {
        registry
            .initialize(self.series(), self)
            .await
            .map_err(SessionGenerationCustodyError::Registry)
    }

    async fn matches_current_keys(&self, wraps: &ShareWraps) -> Result<bool, SessionGenerationCustodyError> {
        let source = self.sealing.source();
        let keys = source
            .keys
            .check_current_keys(&source.tenant)
            .await
            .map_err(map_selection)?;
        Ok(keys
            .iter()
            .map(KeyRef::as_str)
            .eq(wraps.as_slice().iter().map(|wrap| wrap.kek_ref().as_str())))
    }

    /// Verify current Wrap admission before debit and again after opening the shares.
    /// A change during issue burns the reservation and returns no key.
    pub async fn lease_for_seal(
        &self,
        registry: &SessionGenerationRegistry,
        units: SealingUnits,
    ) -> Result<SealLease, SessionGenerationCustodyError> {
        let reservation = registry
            .reserve(self.series(), units, self)
            .await
            .map_err(SessionGenerationCustodyError::Registry)?;
        let lease = match self.sealing.lease_for_confirmed_seal(reservation).await {
            Ok(lease) => lease,
            Err(error) => return Err(self.propagate_sealing_open_error(error).await),
        };
        if !self.matches_current_keys_propagating(&lease.wraps).await? {
            return Err(SessionGenerationCustodyError::Denied);
        }
        Ok(lease)
    }

    /// Only generations at or before the registry head can be opened.
    /// The current generation has a single authoritative ordered wrap list.
    pub async fn lease_for_open(
        &self,
        registry: &SessionGenerationRegistry,
        key_ref: &DataKeyRef,
        wraps: &ShareWraps,
    ) -> Result<OpenLease, SessionGenerationCustodyError> {
        self.sealing.source().ensure_key_ref(key_ref)?;
        let current = registry
            .current(self.series())
            .await
            .map_err(SessionGenerationCustodyError::Registry)?;
        if key_ref.generation().get() > current.key_ref().generation().get()
            || (key_ref == current.key_ref() && wraps != current.wraps())
        {
            return Err(SessionGenerationCustodyError::Invalid);
        }
        self.open_stored(key_ref, wraps).await
    }

    pub(crate) async fn open_stored(
        &self,
        key_ref: &DataKeyRef,
        wraps: &ShareWraps,
    ) -> Result<OpenLease, SessionGenerationCustodyError> {
        match LeaseForOpen::lease_for_open(&self.sealing, key_ref, wraps).await {
            Ok(lease) => Ok(lease),
            Err(error) => Err(self.propagate_sealing_open_error(error).await),
        }
    }

    async fn matches_current_keys_propagating(
        &self,
        wraps: &ShareWraps,
    ) -> Result<bool, SessionGenerationCustodyError> {
        match self.matches_current_keys(wraps).await {
            Err(SessionGenerationCustodyError::MandatoryKeyUseDenied) => Err(self.propagate_key_use_denied().await),
            other => other,
        }
    }

    async fn authorize_current_keys_propagating(&self) -> Result<Vec<KeyRef>, SessionGenerationCustodyError> {
        let source = self.sealing.source();
        match source.keys.check_current_keys(&source.tenant).await {
            Ok(keys) => Ok(keys),
            Err(KeyCheckError::KeyUseDenied) => Err(self.propagate_key_use_denied().await),
            Err(error) => Err(map_selection(error)),
        }
    }

    async fn propagate_key_use_denied(&self) -> SessionGenerationCustodyError {
        match self.invalidations.publish_key_use_denied(self.series()).await {
            Ok(_) => SessionGenerationCustodyError::Denied,
            Err(error) => SessionGenerationCustodyError::Invalidation(error),
        }
    }

    async fn propagate_sealing_prepare(
        &self,
        error: KeyManagementSealingError<SessionGenerationCustodyError, <M as WrapDek>::Error>,
    ) -> SessionGenerationCustodyError
    where
        <M as WrapDek>::Error: Error + Send + Sync + 'static,
    {
        match error {
            KeyManagementSealingError::Selection(SessionGenerationCustodyError::MandatoryKeyUseDenied) => {
                self.propagate_key_use_denied().await
            }
            KeyManagementSealingError::Wrapping(error) if is_key_use_denied(&error) => {
                self.propagate_key_use_denied().await
            }
            KeyManagementSealingError::Selection(error) => error,
            other => SessionGenerationCustodyError::Prepare(Box::new(other)),
        }
    }

    async fn propagate_sealing_open_error(
        &self,
        error: KeyManagementSealingError<SessionGenerationCustodyError, <M as WrapDek>::Error>,
    ) -> SessionGenerationCustodyError
    where
        <M as WrapDek>::Error: Error + Send + Sync + 'static,
    {
        match error {
            KeyManagementSealingError::Selection(SessionGenerationCustodyError::MandatoryKeyUseDenied) => {
                self.propagate_key_use_denied().await
            }
            KeyManagementSealingError::Unwrapping(error) if is_key_use_denied(&error) => {
                self.propagate_key_use_denied().await
            }
            KeyManagementSealingError::Selection(error) => error,
            other => SessionGenerationCustodyError::Open(Box::new(other)),
        }
    }
}

impl<C, H, T, V, M> SessionGenerationCustodyPort
    for SessionGenerationCustody<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>
where
    C: CurrentTokenSetKey + 'static,
    H: TokenSetKeyHistory + 'static,
    T: TenantKeyTierSource + 'static,
    V: KeyAdmissionView + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
    <M as WrapDek>::Error: Error + Send + Sync + 'static,
{
    type Error = SessionGenerationCustodyError;

    async fn prepare(&self, key_ref: &DataKeyRef) -> Result<ShareWraps, Self::Error> {
        let source = self.sealing.source();
        source.ensure_key_ref(key_ref)?;
        let wrapping_keys = self.authorize_current_keys_propagating().await?;
        let selection = SealingKeySet::new(key_ref.series_id().clone(), key_ref.generation(), wrapping_keys)
            .map_err(|_| SessionGenerationCustodyError::Invalid)?;
        match self.sealing.prepare_share_wraps(&selection).await {
            Ok(wraps) => Ok(wraps),
            Err(error) => Err(self.propagate_sealing_prepare(error).await),
        }
    }

    async fn verify(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<(), Self::Error> {
        self.sealing.source().ensure_key_ref(key_ref)?;
        if !self.matches_current_keys_propagating(wraps).await? {
            return Err(SessionGenerationCustodyError::Denied);
        }
        self.open_stored(key_ref, wraps).await.map(|_| ())
    }

    async fn verify_for_reuse(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<bool, Self::Error> {
        self.open_stored(key_ref, wraps).await?;
        self.matches_current_keys_propagating(wraps).await
    }
}

fn map_selection(error: KeyCheckError) -> SessionGenerationCustodyError {
    if let KeyCheckError::Selection(reason) = error {
        return match reason {
            TokenSetKeySelectionError::Denied => SessionGenerationCustodyError::Denied,
            TokenSetKeySelectionError::Unavailable => SessionGenerationCustodyError::Unavailable,
            TokenSetKeySelectionError::UnknownGeneration | TokenSetKeySelectionError::Invalid => {
                SessionGenerationCustodyError::Invalid
            }
        };
    }
    SessionGenerationCustodyError::MandatoryKeyUseDenied
}

fn is_key_use_denied<E: Error + 'static>(error: &E) -> bool {
    let mut current: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(error) = current {
        if error
            .downcast_ref::<KeyOperationError>()
            .is_some_and(|operation| matches!(operation, KeyOperationError::KeyUseDenied(_)))
        {
            return true;
        }
        current = error.source();
    }
    false
}
