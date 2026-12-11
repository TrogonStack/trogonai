//! Reference Key Management adapter for share wrapping and derivation.
//!
//! Each seal generates fresh random shares and wraps them immediately. This is
//! not the ADR 0083 production issuer or lease cache: it does not reserve
//! units, select an authoritative generation, cache leases, or name claim
//! blobs. Those belong to the lease service. Files and other holders consume
//! the `LeaseForSeal`/`LeaseForOpen` boundary; they do not own shares.

use std::error::Error;
use std::future::Future;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, Dek, KeyPurpose, KeyRef, MaterialSuite, ResourceId, ResourceTypeId, TenantId,
    UnwrapDek, WrapDek, WrappedDek,
};
use zeroize::Zeroizing;

use crate::lease::{LeaseForOpen, LeaseForSeal, OpenLease, SealLease};
use crate::value::{
    DataKeyRef, Generation, KekRef, SealingAlgorithm, SeriesId, Share, ShareWrap, ShareWraps, WrappingAlgorithm,
};

const SEALING_PURPOSE: &str = "sealing";
const SEALING_RESOURCE_TYPE: &str = "trogon.sealing/series";
const KEY_LEN: usize = 32;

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
        let binding = sealing_binding(series, selection.generation())?;
        let mut shares = Vec::with_capacity(selection.wrapping_keys().len());
        let mut wraps = Vec::with_capacity(selection.wrapping_keys().len());
        for key in selection.wrapping_keys() {
            let mut share = Zeroizing::new([0u8; KEY_LEN]);
            SystemRandom::new()
                .fill(share.as_mut_slice())
                .map_err(|_| KeyManagementSealingError::Random)?;
            let wrapped = self
                .kms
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
        let key_ref = DataKeyRef::new(selection.series().clone(), selection.generation());
        let (data_key, naming_key) = crate::derive::derive_keys(
            &shares,
            SealingAlgorithm::Aes256GcmHkdfSha256,
            selection.series(),
            selection.generation(),
        )
        .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
        Ok(SealLease::new(
            key_ref,
            data_key,
            naming_key,
            ShareWraps::new(wraps).map_err(|_| KeyManagementSealingError::InvalidSelection)?,
        ))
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
        let binding = sealing_binding(key_ref.series_id(), key_ref.generation())?;
        let mut shares = Vec::with_capacity(wraps.as_slice().len());
        for (key, wrap) in selection.wrapping_keys().iter().zip(wraps.as_slice()) {
            let wrapped = WrappedDek::new(MaterialSuite::Dek32V1, 1, wrap.wrapped_dek().as_bytes().to_vec())
                .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
            let dek = self
                .kms
                .unwrap_dek(key, &wrapped, &binding)
                .await
                .map_err(KeyManagementSealingError::Unwrapping)?;
            let mut share = Zeroizing::new([0u8; KEY_LEN]);
            share.copy_from_slice(dek.expose());
            shares.push(Share::from_zeroizing(share));
        }
        let (data_key, _) = crate::derive::derive_keys(
            &shares,
            SealingAlgorithm::Aes256GcmHkdfSha256,
            key_ref.series_id(),
            key_ref.generation(),
        )
        .map_err(|_| KeyManagementSealingError::InvalidSelection)?;
        Ok(OpenLease::new(key_ref.clone(), data_key, wraps.clone()))
    }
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
