//! Reference Key Management adapter for share wrapping and derivation.
//!
//! Each seal generates fresh random shares and wraps them immediately. This is
//! not the ADR 0083 production issuer or lease cache: it does not reserve
//! units, select an authoritative generation, cache leases, or name claim
//! blobs. Those belong to the lease service. Files and other holders consume
//! the `LeaseForSeal`/`LeaseForOpen` boundary; they do not own shares.
//!
//! Generation reuse (ADR 0083 Decision 4) is issuer-side only:
//! [`KeyManagementSealing::prepare_share_wraps`] installs fresh wraps for an
//! independently authorized exact key reference, and
//! [`KeyManagementSealing::lease_for_confirmed_seal`] unwraps a previously
//! debited generation's existing wraps into a [`SealLease`] without minting
//! new shares. Open-only [`LeaseForOpen`] authority is never enough for that
//! seal grant.

use std::error::Error;
use std::future::Future;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, Dek, KeyPurpose, KeyRef, MaterialSuite, ResourceId, ResourceTypeId, TenantId,
    UnwrapDek, WrapDek, WrappedDek,
};
use zeroize::Zeroizing;

use crate::constants::{SEALING_PURPOSE, SEALING_RESOURCE_TYPE, SECRET_LEN};
use crate::lease::{LeaseForOpen, LeaseForSeal, OpenLease, SealLease};
use crate::value::{
    DataKeyRef, Generation, KekRef, SealingAlgorithm, SealingUnits, SeriesId, Share, ShareWrap, ShareWraps,
    WrappingAlgorithm,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealingKeySet {
    series: SeriesId,
    generation: Generation,
    wrapping_keys: Vec<KeyRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("sealing key set is invalid")]
pub struct SealingKeySetError;

impl SealingKeySet {
    pub fn new(
        series: SeriesId,
        generation: Generation,
        wrapping_keys: Vec<KeyRef>,
    ) -> Result<Self, SealingKeySetError> {
        if wrapping_keys.is_empty()
            || wrapping_keys.len() > 2
            || wrapping_keys
                .iter()
                .enumerate()
                .any(|(index, key)| wrapping_keys[..index].contains(key))
        {
            return Err(SealingKeySetError);
        }
        Ok(Self {
            series,
            generation,
            wrapping_keys,
        })
    }

    pub fn series(&self) -> &SeriesId {
        &self.series
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn wrapping_keys(&self) -> &[KeyRef] {
        &self.wrapping_keys
    }

    pub fn key_ref(&self) -> DataKeyRef {
        DataKeyRef::new(self.series.clone(), self.generation)
    }
}

/// Resolves authoritative key material for a new seal or the exact stored key
/// set an envelope names. Implementations belong to the Key Custody owner.
pub trait SealingKeySource: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn current_key(
        &self,
        series: &SeriesId,
        units: crate::value::SealingUnits,
    ) -> impl Future<Output = Result<SealingKeySet, Self::Error>> + Send;

    fn stored_key(
        &self,
        key_ref: &DataKeyRef,
        wraps: &ShareWraps,
    ) -> impl Future<Output = Result<SealingKeySet, Self::Error>> + Send;
}

impl<T> SealingKeySource for std::sync::Arc<T>
where
    T: SealingKeySource + ?Sized,
{
    type Error = T::Error;

    async fn current_key(
        &self,
        series: &SeriesId,
        units: crate::value::SealingUnits,
    ) -> Result<SealingKeySet, Self::Error> {
        (**self).current_key(series, units).await
    }

    async fn stored_key(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<SealingKeySet, Self::Error> {
        (**self).stored_key(key_ref, wraps).await
    }
}

/// Trusted issuer interface for a confirmed debit against one generation.
///
/// Implementors must expose the exact key, wraps and units from an acknowledged
/// reservation. The adapter checks wrapping authority but cannot verify the
/// registry revision. Key Custody issues a non-cloneable receipt so consuming
/// it by value spends the debit once.
pub trait ConfirmedSealReservation: Send {
    fn key_ref(&self) -> &DataKeyRef;

    fn wraps(&self) -> &ShareWraps;

    fn units(&self) -> SealingUnits;
}

#[derive(Debug, thiserror::Error)]
pub enum KeyManagementSealingError<S, K>
where
    S: Error + Send + Sync + 'static,
    K: Error + Send + Sync + 'static,
{
    #[error("authoritative sealing key selection failed")]
    Selection(#[source] S),
    #[error("sealing share wrapping failed")]
    Wrapping(#[source] K),
    #[error("sealing share unwrapping failed")]
    Unwrapping(#[source] K),
    #[error("sealing key selection is invalid")]
    InvalidSelection,
    #[error("confirmed seal reservation units must be positive and fit one seal")]
    Units,
    #[error("sealing randomness is unavailable")]
    Random,
}

/// Key Management adapter for the seal/open lease boundary.
///
/// The source supplies authoritative current and stored key sets. This adapter
/// never invents a generation, falls back to a static key, or unwraps with a
/// key the envelope did not name.
#[derive(Clone, Debug)]
pub struct KeyManagementSealing<S, K> {
    source: S,
    kms: K,
}

impl<S, K> KeyManagementSealing<S, K> {
    pub fn new(source: S, kms: K) -> Self {
        Self { source, kms }
    }

    pub fn source(&self) -> &S {
        &self.source
    }

    pub fn kms(&self) -> &K {
        &self.kms
    }
}

impl<S, K> KeyManagementSealing<S, K>
where
    S: SealingKeySource + 'static,
    K: WrapDek + UnwrapDek<Error = <K as WrapDek>::Error> + Send + Sync + 'static,
{
    /// Wraps fresh shares for an independently authorized exact key reference
    /// and ordered wrapping keys. The caller chooses the series, generation,
    /// and keys before calling; this method does not consult
    /// [`SealingKeySource::current_key`] and does not reserve units.
    pub async fn prepare_share_wraps(
        &self,
        selection: &SealingKeySet,
    ) -> Result<ShareWraps, KeyManagementSealingError<S::Error, <K as WrapDek>::Error>> {
        let (_shares, wraps) = wrap_fresh_shares(&self.kms, selection).await?;
        Ok(wraps)
    }

    /// Issues a [`SealLease`] by unwrapping a previously debited generation's
    /// existing wraps, without generating fresh shares.
    ///
    /// Authorization is a by-value [`ConfirmedSealReservation`]: open-only
    /// `stored_key` permission alone is not a seal grant, and a non-cloneable
    /// reservation can be consumed only once. Authoritative ordered wrapping
    /// keys still come from [`SealingKeySource::stored_key`], and the selection
    /// must match the reservation's exact key reference and wrap order. Invalid
    /// units are refused here. This path does not call
    /// [`SealingKeySource::current_key`], so a source that debits inside
    /// `current_key` is not charged again.
    pub async fn lease_for_confirmed_seal(
        &self,
        reservation: impl ConfirmedSealReservation,
    ) -> Result<SealLease, KeyManagementSealingError<S::Error, <K as WrapDek>::Error>> {
        let units = reservation.units();
        if units == SealingUnits::ZERO || units > SealingUnits::SEAL_CAP {
            return Err(KeyManagementSealingError::Units);
        }
        let key_ref = reservation.key_ref().clone();
        let wraps = reservation.wraps().clone();
        drop(reservation);

        let selection = self
            .source
            .stored_key(&key_ref, &wraps)
            .await
            .map_err(KeyManagementSealingError::Selection)?;
        ensure_selection_matches_key_ref_and_wraps(&selection, &key_ref, &wraps)?;
        let shares = unwrap_shares(&self.kms, &selection, &wraps).await?;
        seal_lease_from_shares(&shares, key_ref.series_id(), key_ref.generation(), wraps)
    }
}

impl<S, K> LeaseForSeal for KeyManagementSealing<S, K>
where
    S: SealingKeySource + 'static,
    K: WrapDek + UnwrapDek<Error = <K as WrapDek>::Error> + Send + Sync + 'static,
{
    type Error = KeyManagementSealingError<S::Error, <K as WrapDek>::Error>;

    async fn lease_for_seal(
        &self,
        series: &SeriesId,
        units: crate::value::SealingUnits,
    ) -> Result<SealLease, Self::Error> {
        let selection = self
            .source
            .current_key(series, units)
            .await
            .map_err(KeyManagementSealingError::Selection)?;
        if selection.series() != series {
            return Err(KeyManagementSealingError::InvalidSelection);
        }
        let (shares, wraps) = wrap_fresh_shares(&self.kms, &selection).await?;
        seal_lease_from_shares(&shares, selection.series(), selection.generation(), wraps)
    }
}

impl<S, K> LeaseForOpen for KeyManagementSealing<S, K>
where
    S: SealingKeySource + 'static,
    K: WrapDek + UnwrapDek<Error = <K as WrapDek>::Error> + Send + Sync + 'static,
{
    type Error = KeyManagementSealingError<S::Error, <K as WrapDek>::Error>;

    async fn lease_for_open(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
        let selection = self
            .source
            .stored_key(key_ref, wraps)
            .await
            .map_err(KeyManagementSealingError::Selection)?;
        ensure_selection_matches_key_ref_and_wraps(&selection, key_ref, wraps)?;
        let shares = unwrap_shares(&self.kms, &selection, wraps).await?;
        let (data_key, _) = crate::derive::derive_keys(
            &shares,
            SealingAlgorithm::Aes256GcmHkdfSha256,
            key_ref.series_id(),
            key_ref.generation(),
        )
        .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
        Ok(OpenLease::new(data_key, wraps.clone()))
    }
}

fn ensure_selection_matches_key_ref_and_wraps<S, K>(
    selection: &SealingKeySet,
    key_ref: &DataKeyRef,
    wraps: &ShareWraps,
) -> Result<(), KeyManagementSealingError<S, K>>
where
    S: Error + Send + Sync + 'static,
    K: Error + Send + Sync + 'static,
{
    if selection.series() != key_ref.series_id()
        || selection.generation() != key_ref.generation()
        || selection.wrapping_keys().len() != wraps.as_slice().len()
        || selection
            .wrapping_keys()
            .iter()
            .zip(wraps.as_slice())
            .any(|(key, wrap)| key.as_str() != wrap.kek_ref().as_str())
    {
        return Err(KeyManagementSealingError::InvalidSelection);
    }
    Ok(())
}

async fn wrap_fresh_shares<S, K>(
    kms: &K,
    selection: &SealingKeySet,
) -> Result<(Vec<Share>, ShareWraps), KeyManagementSealingError<S, <K as WrapDek>::Error>>
where
    S: Error + Send + Sync + 'static,
    K: WrapDek + Send + Sync,
{
    let binding = sealing_binding(selection.series(), selection.generation())?;
    let mut shares = Vec::with_capacity(selection.wrapping_keys().len());
    let mut wraps = Vec::with_capacity(selection.wrapping_keys().len());
    for key in selection.wrapping_keys() {
        let mut share = Zeroizing::new([0u8; SECRET_LEN]);
        SystemRandom::new()
            .fill(share.as_mut_slice())
            .map_err(|_| KeyManagementSealingError::Random)?;
        let wrapped = kms
            .wrap_dek(key, Dek::from_bytes(share.clone()), &binding)
            .await
            .map_err(KeyManagementSealingError::Wrapping)?;
        if wrapped.suite() != MaterialSuite::Dek32V1 || wrapped.format_version() != 1 {
            return Err(KeyManagementSealingError::InvalidSelection);
        }
        wraps.push(ShareWrap::new(
            KekRef::new(key.as_str()).map_err(|_| KeyManagementSealingError::InvalidSelection)?,
            WrappingAlgorithm::EnvelopeWrappingV1,
            crate::value::WrappedDek::new(wrapped.adapter_payload().to_vec())
                .map_err(|_| KeyManagementSealingError::InvalidSelection)?,
        ));
        shares.push(Share::from_zeroizing(share));
    }
    Ok((
        shares,
        ShareWraps::new(wraps).map_err(|_| KeyManagementSealingError::InvalidSelection)?,
    ))
}

async fn unwrap_shares<S, K>(
    kms: &K,
    selection: &SealingKeySet,
    wraps: &ShareWraps,
) -> Result<Vec<Share>, KeyManagementSealingError<S, <K as UnwrapDek>::Error>>
where
    S: Error + Send + Sync + 'static,
    K: UnwrapDek + Send + Sync,
{
    let binding = sealing_binding(selection.series(), selection.generation())?;
    let mut shares = Vec::with_capacity(wraps.as_slice().len());
    for (key, wrap) in selection.wrapping_keys().iter().zip(wraps.as_slice()) {
        let wrapped = WrappedDek::new(MaterialSuite::Dek32V1, 1, wrap.wrapped_dek().as_bytes().to_vec())
            .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
        let dek = kms
            .unwrap_dek(key, &wrapped, &binding)
            .await
            .map_err(KeyManagementSealingError::Unwrapping)?;
        let mut share = Zeroizing::new([0u8; SECRET_LEN]);
        share.copy_from_slice(dek.expose());
        shares.push(Share::from_zeroizing(share));
    }
    Ok(shares)
}

fn seal_lease_from_shares<S, K>(
    shares: &[Share],
    series: &SeriesId,
    generation: Generation,
    wraps: ShareWraps,
) -> Result<SealLease, KeyManagementSealingError<S, K>>
where
    S: Error + Send + Sync + 'static,
    K: Error + Send + Sync + 'static,
{
    let (data_key, naming_key) =
        crate::derive::derive_keys(shares, SealingAlgorithm::Aes256GcmHkdfSha256, series, generation)
            .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    Ok(SealLease::new(data_key, naming_key, wraps))
}

fn sealing_binding<S, K>(
    series: &SeriesId,
    generation: Generation,
) -> Result<AuthenticatedBinding, KeyManagementSealingError<S, K>>
where
    S: Error + Send + Sync + 'static,
    K: Error + Send + Sync + 'static,
{
    let tenant = TenantId::new(series.tenant().as_str()).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    let resource_type =
        ResourceTypeId::new(SEALING_RESOURCE_TYPE).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    let resource =
        ResourceId::new(format!("{series}/{generation}")).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    let purpose = KeyPurpose::new(SEALING_PURPOSE).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    let version = BindingVersion::new(1).map_err(|_| KeyManagementSealingError::InvalidSelection)?;
    Ok(AuthenticatedBinding::new(
        tenant,
        resource_type,
        resource,
        purpose,
        version,
    ))
}
