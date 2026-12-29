//! Durable Files generation accounting for the secrets lease authority.

use std::{error::Error, num::NonZeroU64};

use async_nats::jetstream::context;
use trogon_nats::jetstream::{NativeKvCasError, NativeKvKey, NativeKvReadError};
use trogon_sealing::{DataKeyRef, SealingUnits, SeriesId, ShareWraps};

mod record;

pub use crate::generation_accounting::SEALING_DATA_KEYS_BUCKET;
pub use record::FilesGeneration;

use crate::generation_accounting::{AccountingStore, GenerationCustody as SharedCustody, files_series_key};
use record::{decode_entry, encode_entry};

/// Supplied by the secrets authority using its tenant registrations and Key Management data plane.
pub trait FilesGenerationCustody: Sync {
    type Error: Error + Send + Sync + 'static;

    /// Wraps fresh shares bound to this exact reference, in tenant-state order.
    fn prepare(&self, key_ref: &DataKeyRef) -> impl Future<Output = Result<ShareWraps, Self::Error>> + Send;

    /// Proves that every required wrap matches the authoritative ordered key set and opens
    /// under the exact tenant, purpose, series and generation binding.
    fn verify(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

struct FilesCustody<'a, C: FilesGenerationCustody>(&'a C);

impl<C: FilesGenerationCustody> SharedCustody for FilesCustody<'_, C> {
    type Error = C::Error;

    fn prepare(&self, key_ref: &DataKeyRef) -> impl Future<Output = Result<ShareWraps, Self::Error>> + Send {
        self.0.prepare(key_ref)
    }

    fn verify(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> impl Future<Output = Result<(), Self::Error>> + Send {
        self.0.verify(key_ref, wraps)
    }
}

/// An acknowledged debit against one generation. The service still owns lease issuance.
#[derive(Debug)]
pub struct FilesGenerationReservation {
    generation: FilesGeneration,
    units: SealingUnits,
    revision: NonZeroU64,
}

impl FilesGenerationReservation {
    pub fn generation(&self) -> &FilesGeneration {
        &self.generation
    }

    pub fn units(&self) -> SealingUnits {
        self.units
    }

    pub fn revision(&self) -> NonZeroU64 {
        self.revision
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FilesGenerationError {
    #[error("only an OBJ_files object-store series is supported")]
    Series,
    #[error("the requested units must fit one Files seal and be positive")]
    Units,
    #[error("the sealing registry stream does not meet its durable native KV profile")]
    Configuration,
    #[error("the sealing registry stream incarnation changed")]
    StreamChanged,
    #[error("the sealing registry stream could not be inspected")]
    Stream(#[source] context::GetStreamError),
    #[error("the Files generation record could not be read")]
    Read(#[from] NativeKvReadError),
    #[error("the Files series has no initialized generation")]
    Missing,
    #[error("the Files series is already initialized")]
    AlreadyInitialized,
    #[error("the Files generation record is a tombstone")]
    Tombstone,
    #[error("the Files generation record is invalid for this series")]
    Corrupt,
    #[error("the Files generation's clock moved backwards or is out of range")]
    Clock,
    #[error("the Files series has exhausted its generation numbers")]
    GenerationExhausted,
    #[error("the Files generation wraps failed custody verification")]
    Custody(#[source] Box<dyn Error + Send + Sync>),
    #[error("the Files generation wraps must name one or two distinct keys")]
    Wraps,
    #[error("the Files generation write was refused or its acknowledgement was uncertain")]
    Write(#[from] NativeKvCasError),
    #[error("the Files generation registry exhausted its compare-and-set retry budget")]
    Contended,
}

#[derive(Clone)]
pub struct FilesGenerationRegistry {
    store: AccountingStore,
}

impl FilesGenerationRegistry {
    /// Binds an existing protected KV stream. Provisioning owns its creation.
    pub async fn bind(context: async_nats::jetstream::Context) -> Result<Self, FilesGenerationError> {
        Ok(Self {
            store: AccountingStore::bind(context).await?,
        })
    }

    #[cfg(test)]
    pub(crate) async fn bind_with_replicas(
        context: async_nats::jetstream::Context,
        replicas: usize,
    ) -> Result<Self, FilesGenerationError> {
        Ok(Self {
            store: AccountingStore::bind_with_replicas(context, replicas).await?,
        })
    }

    /// Privileged provisioning for a new sealed-from-creation series. The first debit is separate.
    pub async fn initialize(
        &self,
        series: &SeriesId,
        custody: &impl FilesGenerationCustody,
    ) -> Result<(), FilesGenerationError> {
        let key = files_key(series)?;
        Ok(self
            .store
            .initialize(series, &key, &FilesCustody(custody), encode_entry, |bytes| {
                decode_entry(series, bytes)
            })
            .await?)
    }

    /// Reads current accounting metadata. For an open lease, the service owns verification
    /// of both current and historical envelope references and the corresponding wraps.
    pub async fn current(&self, series: &SeriesId) -> Result<FilesGeneration, FilesGenerationError> {
        let key = files_key(series)?;
        let entry = self
            .store
            .current(series, &key, |bytes| decode_entry(series, bytes))
            .await?;
        Ok(FilesGeneration::from_entry(entry))
    }

    /// Charges units on the exact verified current generation, installing a verified successor
    /// and its first debit in the same CAS when age or the unit budget requires rotation.
    pub async fn reserve(
        &self,
        series: &SeriesId,
        units: SealingUnits,
        custody: &impl FilesGenerationCustody,
    ) -> Result<FilesGenerationReservation, FilesGenerationError> {
        let key = files_key(series)?;
        let (generation, units, revision) = self
            .store
            .reserve(series, &key, units, &FilesCustody(custody), encode_entry, |bytes| {
                decode_entry(series, bytes)
            })
            .await?;
        Ok(FilesGenerationReservation {
            generation: FilesGeneration::from_entry(generation),
            units,
            revision,
        })
    }

    #[cfg(test)]
    async fn read(
        &self,
        series: &SeriesId,
        key: &NativeKvKey,
    ) -> Result<Option<(NonZeroU64, FilesGeneration)>, FilesGenerationError> {
        Ok(self
            .store
            .read_decoded(key, &|bytes| decode_entry(series, bytes))
            .await?
            .map(|(revision, entry)| (revision, FilesGeneration::from_entry(entry))))
    }

    #[cfg(test)]
    async fn commit(
        &self,
        key: &NativeKvKey,
        revision: u64,
        entry: &FilesGeneration,
    ) -> Result<NonZeroU64, FilesGenerationError> {
        Ok(self.store.commit(key, revision, &entry.encode()).await?)
    }
}

fn files_key(series: &SeriesId) -> Result<NativeKvKey, FilesGenerationError> {
    Ok(files_series_key(series)?)
}

#[cfg(test)]
mod tests;
