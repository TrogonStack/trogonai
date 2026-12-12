use std::error::Error;
use std::future::Future;

use trogonai_proto::sealing::v1::SealedContent;
use zeroize::Zeroizing;

use crate::context::SealingContext;
use crate::envelope::{EnvelopeError, SealedEnvelope};
use crate::sealer::{OpenError, Opener, SealError, Sealer};
use crate::value::{DataKey, DataKeyRef, Generation, NamingKey, SealTooLargeError, SealingUnits, SeriesId, ShareWraps};

#[derive(Clone, Debug)]
pub struct SealLease {
    pub key_ref: DataKeyRef,
    pub data_key: DataKey,
    pub naming_key: NamingKey,
    pub wraps: ShareWraps,
}

impl SealLease {
    pub fn new(key_ref: DataKeyRef, data_key: DataKey, naming_key: NamingKey, wraps: ShareWraps) -> Self {
        Self {
            key_ref,
            data_key,
            naming_key,
            wraps,
        }
    }

    pub fn generation(&self) -> Generation {
        self.key_ref.generation()
    }
}

#[derive(Clone, Debug)]
pub struct OpenLease {
    pub key_ref: DataKeyRef,
    pub data_key: DataKey,
    pub wraps: ShareWraps,
}

impl OpenLease {
    pub fn new(key_ref: DataKeyRef, data_key: DataKey, wraps: ShareWraps) -> Self {
        Self {
            key_ref,
            data_key,
            wraps,
        }
    }

    pub fn generation(&self) -> Generation {
        self.key_ref.generation()
    }
}

/// Supplies a data-key lease for one seal operation. Implementations own
/// authoritative generation selection, reservation and custody wrapping.
pub trait LeaseForSeal: Send + Sync + 'static {
    type Error: Error + Send + Sync + 'static;

    fn lease_for_seal(
        &self,
        series: &SeriesId,
        units: SealingUnits,
    ) -> impl Future<Output = Result<SealLease, Self::Error>> + Send;
}

/// Supplies the exact stored data-key lease an envelope names.
pub trait LeaseForOpen: Send + Sync + 'static {
    type Error: Error + Send + Sync + 'static;

    fn lease_for_open(
        &self,
        key_ref: &DataKeyRef,
        wraps: &ShareWraps,
    ) -> impl Future<Output = Result<OpenLease, Self::Error>> + Send;
}

impl<T: LeaseForSeal> LeaseForSeal for std::sync::Arc<T> {
    type Error = T::Error;

    async fn lease_for_seal(&self, series: &SeriesId, units: SealingUnits) -> Result<SealLease, Self::Error> {
        (**self).lease_for_seal(series, units).await
    }
}

impl<T: LeaseForOpen> LeaseForOpen for std::sync::Arc<T> {
    type Error = T::Error;

    async fn lease_for_open(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
        (**self).lease_for_open(key_ref, wraps).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LeasedSealError<E>
where
    E: Error + Send + Sync + 'static,
{
    #[error("sealing lease is unavailable")]
    Lease(#[source] E),
    #[error("sealing lease does not cover the requested context")]
    LeaseScope,
    #[error("plaintext is too large for one seal")]
    Units(#[from] SealTooLargeError),
    #[error(transparent)]
    Seal(#[from] SealError),
}

#[derive(Debug)]
pub struct LeasedSealer<L> {
    leases: L,
}

impl<L> LeasedSealer<L> {
    pub fn new(leases: L) -> Self {
        Self { leases }
    }

    pub fn leases(&self) -> &L {
        &self.leases
    }
}

impl<L> LeasedSealer<L>
where
    L: LeaseForSeal,
{
    pub async fn seal(
        &self,
        context: &SealingContext,
        plaintext: &[u8],
    ) -> Result<SealedContent, LeasedSealError<L::Error>> {
        self.seal_envelope(context, plaintext)
            .await
            .map(|envelope| SealedContent::from(&envelope))
    }

    pub async fn seal_envelope(
        &self,
        context: &SealingContext,
        plaintext: &[u8],
    ) -> Result<SealedEnvelope, LeasedSealError<L::Error>> {
        let units = SealingUnits::for_seal(plaintext.len())?;
        let lease = self
            .leases
            .lease_for_seal(&context.series_id(), units)
            .await
            .map_err(LeasedSealError::Lease)?;
        if lease.key_ref.series_id() != &context.series_id() {
            return Err(LeasedSealError::LeaseScope);
        }
        Sealer::new(lease.generation(), lease.data_key, lease.wraps)
            .seal_envelope(context, plaintext)
            .map_err(LeasedSealError::Seal)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LeasedOpenError<E>
where
    E: Error + Send + Sync + 'static,
{
    #[error("opening lease is unavailable")]
    Lease(#[source] E),
    #[error("opening lease does not match the envelope")]
    LeaseScope,
    #[error(transparent)]
    Envelope(#[from] EnvelopeError),
    #[error(transparent)]
    Open(#[from] OpenError),
}

#[derive(Debug)]
pub struct LeasedOpener<L> {
    leases: L,
}

impl<L> LeasedOpener<L> {
    pub fn new(leases: L) -> Self {
        Self { leases }
    }

    pub fn leases(&self) -> &L {
        &self.leases
    }
}

impl<L> LeasedOpener<L>
where
    L: LeaseForOpen,
{
    pub async fn open(
        &self,
        content: &SealedContent,
        context: &SealingContext,
    ) -> Result<Zeroizing<Vec<u8>>, LeasedOpenError<L::Error>> {
        let envelope = SealedEnvelope::try_from(content)?;
        self.open_envelope(&envelope, context).await
    }

    pub async fn open_envelope(
        &self,
        envelope: &SealedEnvelope,
        context: &SealingContext,
    ) -> Result<Zeroizing<Vec<u8>>, LeasedOpenError<L::Error>> {
        if envelope.series_id() != &context.series_id() {
            return Err(LeasedOpenError::Open(OpenError::SeriesMismatch {
                expected: context.series_id(),
                found: envelope.series_id().clone(),
            }));
        }
        if envelope.layout() != context.layout() {
            return Err(LeasedOpenError::Open(OpenError::LayoutMismatch {
                expected: context.layout(),
                found: envelope.layout(),
            }));
        }
        let lease = self
            .leases
            .lease_for_open(
                &DataKeyRef::new(envelope.series_id().clone(), envelope.generation()),
                envelope.wraps(),
            )
            .await
            .map_err(LeasedOpenError::Lease)?;
        let expected = DataKeyRef::new(envelope.series_id().clone(), envelope.generation());
        if lease.key_ref != expected || &lease.wraps != envelope.wraps() {
            return Err(LeasedOpenError::LeaseScope);
        }
        Opener::new(lease.generation(), lease.data_key)
            .open_envelope(envelope, context)
            .map_err(LeasedOpenError::Open)
    }
}
