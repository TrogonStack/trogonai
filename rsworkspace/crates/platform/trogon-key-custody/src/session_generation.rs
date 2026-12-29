//! Durable Session generation accounting for the secrets lease authority.

use std::{error::Error, num::NonZeroU64};

use async_nats::jetstream::context;
use trogon_nats::jetstream::{NativeKvCasError, NativeKvKey, NativeKvReadError};
use trogon_sealing::{ConfirmedSealReservation, DataKeyRef, SealingUnits, SeriesId, ShareWraps};

mod record;

pub use crate::generation_accounting::SEALING_DATA_KEYS_BUCKET;
pub use record::SessionGeneration;

use crate::generation_accounting::{AccountingStore, GenerationCustody as SharedCustody, session_series_key};
use record::{decode_entry, encode_entry};

/// Supplied by the secrets authority using its tenant registrations and Key Management data plane.
pub trait SessionGenerationCustody: Sync {
    type Error: Error + Send + Sync + 'static;

    /// Wraps fresh shares bound to this exact reference, in tenant-state order.
    fn prepare(&self, key_ref: &DataKeyRef) -> impl Future<Output = Result<ShareWraps, Self::Error>> + Send;

    /// Proves that every required wrap matches the authoritative ordered key set and opens
    /// under the exact tenant, purpose, series and generation binding.
    fn verify(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Verify the stored wraps. Return false only when they still open but the
    /// tenant now requires a different key set. A failed check must return an error.
    fn verify_for_reuse(
        &self,
        key_ref: &DataKeyRef,
        wraps: &ShareWraps,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        async move {
            self.verify(key_ref, wraps).await?;
            Ok(true)
        }
    }
}

struct SessionCustody<'a, C: SessionGenerationCustody>(&'a C);

impl<C: SessionGenerationCustody> SharedCustody for SessionCustody<'_, C> {
    type Error = C::Error;

    fn prepare(&self, key_ref: &DataKeyRef) -> impl Future<Output = Result<ShareWraps, Self::Error>> + Send {
        self.0.prepare(key_ref)
    }

    fn verify(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.0.verify(key_ref, wraps)
    }

    fn verify_for_reuse(
        &self,
        key_ref: &DataKeyRef,
        wraps: &ShareWraps,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        self.0.verify_for_reuse(key_ref, wraps)
    }
}

/// An acknowledged debit against one generation. The service still owns lease issuance.
#[derive(Debug)]
pub struct SessionGenerationReservation {
    generation: SessionGeneration,
    units: SealingUnits,
    revision: NonZeroU64,
}

impl SessionGenerationReservation {
    pub fn generation(&self) -> &SessionGeneration {
        &self.generation
    }

    pub fn units(&self) -> SealingUnits {
        self.units
    }

    pub fn revision(&self) -> NonZeroU64 {
        self.revision
    }
}

impl ConfirmedSealReservation for SessionGenerationReservation {
    fn key_ref(&self) -> &DataKeyRef {
        self.generation.key_ref()
    }

    fn wraps(&self) -> &ShareWraps {
        self.generation.wraps()
    }

    fn units(&self) -> SealingUnits {
        self.units
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionGenerationError {
    #[error("only a SESSION_EVENTS stream series is supported")]
    Series,
    #[error("a Session seal requires exactly one unit")]
    Units,
    #[error("the sealing registry stream does not meet its durable native KV profile")]
    Configuration,
    #[error("the sealing registry stream incarnation changed")]
    StreamChanged,
    #[error("the sealing registry stream could not be inspected")]
    Stream(#[source] context::GetStreamError),
    #[error("the Session generation record could not be read")]
    Read(#[from] NativeKvReadError),
    #[error("the Session series has no initialized generation")]
    Missing,
    #[error("the Session series is already initialized")]
    AlreadyInitialized,
    #[error("the Session generation record is a tombstone")]
    Tombstone,
    #[error("the Session generation record is invalid for this series")]
    Corrupt,
    #[error("the Session generation's clock moved backwards or is out of range")]
    Clock,
    #[error("the Session series has exhausted its generation numbers")]
    GenerationExhausted,
    #[error("the Session generation wraps failed custody verification")]
    Custody(#[source] Box<dyn Error + Send + Sync>),
    #[error("the Session generation wraps must name one or two distinct keys")]
    Wraps,
    #[error("the Session generation write was refused or its acknowledgement was uncertain")]
    Write(#[from] NativeKvCasError),
    #[error("the Session generation registry exhausted its compare-and-set retry budget")]
    Contended,
}

#[derive(Clone)]
pub struct SessionGenerationRegistry {
    store: AccountingStore,
}

impl SessionGenerationRegistry {
    /// Binds an existing protected KV stream. Provisioning owns its creation.
    pub async fn bind(context: async_nats::jetstream::Context) -> Result<Self, SessionGenerationError> {
        Ok(Self {
            store: AccountingStore::bind(context).await?,
        })
    }

    #[cfg(test)]
    pub(crate) async fn bind_with_replicas(
        context: async_nats::jetstream::Context,
        replicas: usize,
    ) -> Result<Self, SessionGenerationError> {
        Ok(Self {
            store: AccountingStore::bind_with_replicas(context, replicas).await?,
        })
    }

    /// Privileged provisioning for a new sealed-from-creation series. The first debit is separate.
    pub async fn initialize(
        &self,
        series: &SeriesId,
        custody: &impl SessionGenerationCustody,
    ) -> Result<(), SessionGenerationError> {
        let key = session_key(series)?;
        Ok(self
            .store
            .initialize(series, &key, &SessionCustody(custody), encode_entry, |bytes| {
                decode_entry(series, bytes)
            })
            .await?)
    }

    /// Reads current accounting metadata. For an open lease, the service owns verification
    /// of both current and historical envelope references and the corresponding wraps.
    pub async fn current(&self, series: &SeriesId) -> Result<SessionGeneration, SessionGenerationError> {
        let key = session_key(series)?;
        let entry = self
            .store
            .current(series, &key, |bytes| decode_entry(series, bytes))
            .await?;
        Ok(SessionGeneration::from_entry(entry))
    }

    /// Charges units on the exact verified current generation, installing a verified successor
    /// and its first debit in the same CAS when age, budget or a changed key set requires rotation.
    pub async fn reserve(
        &self,
        series: &SeriesId,
        units: SealingUnits,
        custody: &impl SessionGenerationCustody,
    ) -> Result<SessionGenerationReservation, SessionGenerationError> {
        let key = session_key(series)?;
        if units.get() != 1 {
            return Err(SessionGenerationError::Units);
        }
        let (generation, units, revision) = self
            .store
            .reserve(series, &key, units, &SessionCustody(custody), encode_entry, |bytes| {
                decode_entry(series, bytes)
            })
            .await?;
        Ok(SessionGenerationReservation {
            generation: SessionGeneration::from_entry(generation),
            units,
            revision,
        })
    }

    #[cfg(test)]
    async fn commit(
        &self,
        key: &NativeKvKey,
        revision: u64,
        entry: &SessionGeneration,
    ) -> Result<NonZeroU64, SessionGenerationError> {
        Ok(self.store.commit(key, revision, &entry.encode()).await?)
    }
}

fn session_key(series: &SeriesId) -> Result<NativeKvKey, SessionGenerationError> {
    Ok(session_series_key(series)?)
}

#[cfg(test)]
mod tests;
