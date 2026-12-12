//! Durable Files generation accounting for the secrets lease authority.

use std::{error::Error, num::NonZeroU64, time::SystemTime};

use async_nats::jetstream::{Context, context, kv};
use trogon_nats::{
    NatsToken,
    jetstream::{
        NativeKvCasError, NativeKvExpectation, NativeKvKey, NativeKvReadError, NativeKvScope, NativeKvUpdate,
        StrictNativeKvStore, conditional_native_kv_update,
    },
};
use trogon_sealing::{DataKeyRef, Generation, SealingUnits, SeriesId, ShareWraps, StoreName};

mod constants;
mod profile;
mod record;

pub use constants::SEALING_DATA_KEYS_BUCKET;
pub use record::FilesGeneration;

use constants::{MAX_CAS_ATTEMPTS, MINIMUM_REPLICAS, READ_TIMEOUT, RECORD_LIMIT};
use profile::RegistryProfile;

/// Supplied by the secrets authority using its tenant registrations and Key Management data plane.
pub trait FilesGenerationCustody: Sync {
    type Error: Error + Send + Sync + 'static;

    /// Wraps fresh shares bound to this exact reference, in tenant-state order.
    fn prepare(&self, key_ref: &DataKeyRef) -> impl Future<Output = Result<ShareWraps, Self::Error>> + Send;

    /// Proves that every required wrap matches the authoritative ordered key set and opens
    /// under the exact tenant, purpose, series and generation binding.
    fn verify(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> impl Future<Output = Result<(), Self::Error>> + Send;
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
    context: Context,
    store: StrictNativeKvStore,
    scope: NativeKvScope,
    profile: RegistryProfile,
}

impl FilesGenerationRegistry {
    /// Binds an existing protected KV stream. Provisioning owns its creation.
    pub async fn bind(context: Context) -> Result<Self, FilesGenerationError> {
        Self::bind_with_replicas(context, MINIMUM_REPLICAS).await
    }

    async fn bind_with_replicas(context: Context, replicas: usize) -> Result<Self, FilesGenerationError> {
        let bucket = NatsToken::new(SEALING_DATA_KEYS_BUCKET).map_err(|_| FilesGenerationError::Configuration)?;
        let scope = NativeKvScope::new(bucket)?;
        let profile = RegistryProfile::bind(&context, &scope, replicas).await?;
        let store = StrictNativeKvStore::new(context.clone(), scope.clone(), RECORD_LIMIT, READ_TIMEOUT).await?;
        Ok(Self {
            context,
            store,
            scope,
            profile,
        })
    }

    /// Privileged provisioning for a new sealed-from-creation series. The first debit is separate.
    pub async fn initialize(
        &self,
        series: &SeriesId,
        custody: &impl FilesGenerationCustody,
    ) -> Result<(), FilesGenerationError> {
        let key = files_key(series)?;
        retry_on_conflict(async || {
            if self.read(series, &key).await?.is_some() {
                return Err(FilesGenerationError::AlreadyInitialized);
            }
            let first = Generation::new(1).map_err(|_| FilesGenerationError::GenerationExhausted)?;
            let created_at = SystemTime::now();
            let entry = prepare(series, first, SealingUnits::ZERO, created_at, custody).await?;
            self.commit(&key, 0, &entry).await?;
            Ok(())
        })
        .await
    }

    /// Reads current accounting metadata. For an open lease, the service owns verification
    /// of both current and historical envelope references and the corresponding wraps.
    pub async fn current(&self, series: &SeriesId) -> Result<FilesGeneration, FilesGenerationError> {
        let key = files_key(series)?;
        let (_, current) = self.read(series, &key).await?.ok_or(FilesGenerationError::Missing)?;
        self.profile.inspect(&self.context, &self.scope).await?;
        Ok(current)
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
        if units == SealingUnits::ZERO || units > SealingUnits::SEAL_CAP {
            return Err(FilesGenerationError::Units);
        }
        retry_on_conflict(async || {
            let (revision, mut current) = self.read(series, &key).await?.ok_or(FilesGenerationError::Missing)?;
            verify(custody, current.key_ref(), current.wraps()).await?;
            let now = SystemTime::now();
            let generation = if current.try_reserve(units, now)? {
                current
            } else {
                let successor = current.successor()?;
                prepare(series, successor, units, now, custody).await?
            };
            let revision = self.commit(&key, revision.get(), &generation).await?;
            Ok(FilesGenerationReservation {
                generation,
                units,
                revision,
            })
        })
        .await
    }

    async fn read(
        &self,
        series: &SeriesId,
        key: &NativeKvKey,
    ) -> Result<Option<(NonZeroU64, FilesGeneration)>, FilesGenerationError> {
        let Some(entry) = self.store.read_entry(key.as_str()).await? else {
            return Ok(None);
        };
        if entry.operation != kv::Operation::Put {
            return Err(FilesGenerationError::Tombstone);
        }
        let revision = NonZeroU64::new(entry.revision).ok_or(FilesGenerationError::Corrupt)?;
        Ok(Some((revision, FilesGeneration::decode(series, &entry.value)?)))
    }

    async fn commit(
        &self,
        key: &NativeKvKey,
        revision: u64,
        entry: &FilesGeneration,
    ) -> Result<NonZeroU64, FilesGenerationError> {
        let head = self.profile.inspect(&self.context, &self.scope).await?;
        let expected = NativeKvExpectation::from_sequences(revision, head)?;
        let update = NativeKvUpdate::new(&self.scope, key, entry.encode(), expected, RECORD_LIMIT);
        Ok(conditional_native_kv_update(&self.context, update).await?)
    }
}

fn files_key(series: &SeriesId) -> Result<NativeKvKey, FilesGenerationError> {
    if !matches!(series.store(), StoreName::Object(store) if store.bucket().as_str() == "files") {
        return Err(FilesGenerationError::Series);
    }
    Ok(NativeKvKey::new(series.to_string())?)
}

async fn prepare(
    series: &SeriesId,
    generation: Generation,
    units: SealingUnits,
    created_at: SystemTime,
    custody: &impl FilesGenerationCustody,
) -> Result<FilesGeneration, FilesGenerationError> {
    let key_ref = DataKeyRef::new(series.clone(), generation);
    let wraps = custody
        .prepare(&key_ref)
        .await
        .map_err(|error| FilesGenerationError::Custody(Box::new(error)))?;
    record::validate_wraps(&wraps)?;
    verify(custody, &key_ref, &wraps).await?;
    FilesGeneration::new(key_ref, wraps, created_at, units, SystemTime::now())
}

async fn verify(
    custody: &impl FilesGenerationCustody,
    key_ref: &DataKeyRef,
    wraps: &ShareWraps,
) -> Result<(), FilesGenerationError> {
    custody
        .verify(key_ref, wraps)
        .await
        .map_err(|error| FilesGenerationError::Custody(Box::new(error)))
}

async fn retry_on_conflict<T>(
    mut attempt: impl AsyncFnMut() -> Result<T, FilesGenerationError>,
) -> Result<T, FilesGenerationError> {
    for _ in 0..MAX_CAS_ATTEMPTS {
        match attempt().await {
            Err(FilesGenerationError::Write(NativeKvCasError::Conflict)) => continue,
            result => return result,
        }
    }
    Err(FilesGenerationError::Contended)
}

#[cfg(test)]
mod tests;
