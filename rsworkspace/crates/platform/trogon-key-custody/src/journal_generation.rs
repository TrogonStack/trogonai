//! Durable provider-journal generation accounting for the secrets lease authority.

use std::{error::Error, num::NonZeroU64};

use async_nats::jetstream::context;
use trogon_nats::jetstream::{NativeKvCasError, NativeKvKey, NativeKvReadError};
use trogon_sealing::{ConfirmedSealReservation, DataKeyRef, SealingUnits, SeriesId, ShareWraps};

mod constants;
mod record;

pub use crate::generation_accounting::SEALING_DATA_KEYS_BUCKET;
pub use constants::{PROVIDER_PRIMARY_COMPLETIONS_STREAM, PROVIDER_SENDER_RECOVERIES_STREAM};
pub use record::JournalGeneration;

use crate::generation_accounting::{AccountingStore, GenerationCustody as SharedCustody, stream_series_key};
use record::{decode_entry, encode_entry};

/// Exact JetStream store bound into a [`JournalGenerationRegistry`].
///
/// Selected once at bind time. A registry never accepts the sibling journal,
/// `SESSION_EVENTS`, or any other store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum JournalStore {
    PrimaryCompletions,
    SenderRecoveries,
}

impl JournalStore {
    /// Exact JetStream store token for this journal series.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrimaryCompletions => PROVIDER_PRIMARY_COMPLETIONS_STREAM,
            Self::SenderRecoveries => PROVIDER_SENDER_RECOVERIES_STREAM,
        }
    }
}

/// Read through a dedicated, read-only identity. Return None only after
/// proving that the protected journal contains no records for this series.
pub trait RetainedJournalHistory: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;
    fn series(&self) -> &SeriesId;
    fn oldest_retained(&self) -> impl Future<Output = Result<Option<(DataKeyRef, ShareWraps)>, Self::Error>> + Send;
}

/// Supplied by the secrets authority using its tenant registrations and Key Management data plane.
pub trait JournalGenerationCustody: Sync {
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

struct JournalCustody<'a, C: JournalGenerationCustody>(&'a C);

impl<C: JournalGenerationCustody> SharedCustody for JournalCustody<'_, C> {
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
pub struct JournalGenerationReservation {
    generation: JournalGeneration,
    units: SealingUnits,
    revision: NonZeroU64,
}

impl JournalGenerationReservation {
    pub fn generation(&self) -> &JournalGeneration {
        &self.generation
    }

    pub fn units(&self) -> SealingUnits {
        self.units
    }

    pub fn revision(&self) -> NonZeroU64 {
        self.revision
    }
}

impl ConfirmedSealReservation for JournalGenerationReservation {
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
pub enum JournalGenerationError {
    #[error("only the bound provider journal stream series is supported")]
    Series,
    #[error("a journal seal requires exactly one unit")]
    Units,
    #[error("the sealing registry stream does not meet its durable native KV profile")]
    Configuration,
    #[error("the sealing registry stream incarnation changed")]
    StreamChanged,
    #[error("the sealing registry stream could not be inspected")]
    Stream(#[source] context::GetStreamError),
    #[error("the journal generation record could not be read")]
    Read(#[from] NativeKvReadError),
    #[error("the journal series has no initialized generation")]
    Missing,
    #[error("the journal series is already initialized")]
    AlreadyInitialized,
    #[error("the journal generation record is a tombstone")]
    Tombstone,
    #[error("the journal generation record is invalid for this series")]
    Corrupt,
    #[error("the journal generation's clock moved backwards or is out of range")]
    Clock,
    #[error("the journal series has exhausted its generation numbers")]
    GenerationExhausted,
    #[error("the journal generation wraps failed custody verification")]
    Custody(#[source] Box<dyn Error + Send + Sync>),
    #[error("the journal generation wraps must name one or two distinct keys")]
    Wraps,
    #[error("the journal generation write was refused or its acknowledgement was uncertain")]
    Write(#[from] NativeKvCasError),
    #[error("the journal generation registry exhausted its compare-and-set retry budget")]
    Contended,
}

#[derive(Clone)]
pub struct JournalGenerationRegistry {
    store: AccountingStore,
    journal: JournalStore,
}

impl JournalGenerationRegistry {
    /// Binds an existing protected KV stream for exactly one journal store.
    /// Provisioning owns stream creation.
    pub async fn bind(
        context: async_nats::jetstream::Context,
        journal: JournalStore,
    ) -> Result<Self, JournalGenerationError> {
        Ok(Self {
            store: AccountingStore::bind(context).await?,
            journal,
        })
    }

    #[cfg(test)]
    pub(crate) async fn bind_with_replicas(
        context: async_nats::jetstream::Context,
        journal: JournalStore,
        replicas: usize,
    ) -> Result<Self, JournalGenerationError> {
        Ok(Self {
            store: AccountingStore::bind_with_replicas(context, replicas).await?,
            journal,
        })
    }

    pub fn journal(&self) -> JournalStore {
        self.journal
    }

    /// Privileged provisioning for a new sealed-from-creation series. The first debit is separate.
    pub async fn initialize(
        &self,
        series: &SeriesId,
        custody: &impl JournalGenerationCustody,
    ) -> Result<(), JournalGenerationError> {
        let key = journal_key(series, self.journal)?;
        Ok(self
            .store
            .initialize(series, &key, &JournalCustody(custody), encode_entry, |bytes| {
                decode_entry(series, bytes)
            })
            .await?)
    }

    /// Reads current accounting metadata. For an open lease, the service owns verification
    /// of both current and historical envelope references and the corresponding wraps.
    pub async fn current(&self, series: &SeriesId) -> Result<JournalGeneration, JournalGenerationError> {
        let key = journal_key(series, self.journal)?;
        let entry = self
            .store
            .current(series, &key, |bytes| decode_entry(series, bytes))
            .await?;
        Ok(JournalGeneration::from_entry(entry))
    }

    /// Charges units on the exact verified current generation, installing a verified successor
    /// and its first debit in the same CAS when age, budget or a changed key set requires rotation.
    pub async fn reserve(
        &self,
        series: &SeriesId,
        units: SealingUnits,
        custody: &impl JournalGenerationCustody,
    ) -> Result<JournalGenerationReservation, JournalGenerationError> {
        let key = journal_key(series, self.journal)?;
        if units.get() != 1 {
            return Err(JournalGenerationError::Units);
        }
        let (generation, units, revision) = self
            .store
            .reserve(series, &key, units, &JournalCustody(custody), encode_entry, |bytes| {
                decode_entry(series, bytes)
            })
            .await?;
        Ok(JournalGenerationReservation {
            generation: JournalGeneration::from_entry(generation),
            units,
            revision,
        })
    }

    #[cfg(test)]
    async fn commit(
        &self,
        key: &NativeKvKey,
        revision: u64,
        entry: &JournalGeneration,
    ) -> Result<NonZeroU64, JournalGenerationError> {
        Ok(self.store.commit(key, revision, &entry.encode()).await?)
    }
}

fn journal_key(series: &SeriesId, journal: JournalStore) -> Result<NativeKvKey, JournalGenerationError> {
    Ok(stream_series_key(series, journal.as_str())?)
}

#[cfg(test)]
mod tests;
