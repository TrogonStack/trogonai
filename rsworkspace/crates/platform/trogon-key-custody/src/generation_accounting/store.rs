use std::{error::Error, num::NonZeroU64, time::SystemTime};

use async_nats::jetstream::{Context, kv};
use bytes::Bytes;
use trogon_nats::{
    NatsToken,
    jetstream::{
        NativeKvCasError, NativeKvExpectation, NativeKvKey, NativeKvReadError, NativeKvScope, NativeKvUpdate,
        StrictNativeKvStore, conditional_native_kv_update,
    },
};
use trogon_sealing::{DataKeyRef, Generation, SealingUnits, SeriesId, ShareWraps, StoreName};

use super::constants::{
    FILES_OBJECT_BUCKET, MAX_CAS_ATTEMPTS, MINIMUM_REPLICAS, READ_TIMEOUT, RECORD_LIMIT, SEALING_DATA_KEYS_BUCKET,
    SESSION_EVENTS_STREAM,
};
use super::entry::{EntryError, GenerationEntry, validate_wraps};
use super::profile::{ProfileError, RegistryProfile};

/// Supplied by the secrets authority using its tenant registrations and Key Management data plane.
pub(crate) trait GenerationCustody: Sync {
    type Error: Error + Send + Sync + 'static;

    fn prepare(&self, key_ref: &DataKeyRef) -> impl Future<Output = Result<ShareWraps, Self::Error>> + Send;

    fn verify(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> impl Future<Output = Result<(), Self::Error>> + Send;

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

#[derive(Debug)]
pub(crate) enum StoreError {
    Configuration,
    StreamChanged,
    Stream(async_nats::jetstream::context::GetStreamError),
    Read(NativeKvReadError),
    Missing,
    AlreadyInitialized,
    Tombstone,
    Corrupt,
    Clock,
    GenerationExhausted,
    Custody(Box<dyn Error + Send + Sync>),
    Wraps,
    Write(NativeKvCasError),
    Contended,
    Units,
    Series,
}

impl From<ProfileError> for StoreError {
    fn from(error: ProfileError) -> Self {
        match error {
            ProfileError::Configuration => Self::Configuration,
            ProfileError::StreamChanged => Self::StreamChanged,
            ProfileError::Stream(error) => Self::Stream(error),
        }
    }
}

impl From<NativeKvReadError> for StoreError {
    fn from(error: NativeKvReadError) -> Self {
        Self::Read(error)
    }
}

impl From<NativeKvCasError> for StoreError {
    fn from(error: NativeKvCasError) -> Self {
        Self::Write(error)
    }
}

impl From<EntryError> for StoreError {
    fn from(error: EntryError) -> Self {
        match error {
            EntryError::Clock => Self::Clock,
            EntryError::GenerationExhausted => Self::GenerationExhausted,
            EntryError::Wraps => Self::Wraps,
        }
    }
}

#[derive(Clone)]
pub(crate) struct AccountingStore {
    pub(crate) context: Context,
    store: StrictNativeKvStore,
    pub(crate) scope: NativeKvScope,
    profile: RegistryProfile,
}

impl AccountingStore {
    pub(crate) async fn bind(context: Context) -> Result<Self, StoreError> {
        Self::bind_with_replicas(context, MINIMUM_REPLICAS).await
    }

    pub(crate) async fn bind_with_replicas(context: Context, replicas: usize) -> Result<Self, StoreError> {
        let bucket = NatsToken::new(SEALING_DATA_KEYS_BUCKET).map_err(|_| StoreError::Configuration)?;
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

    pub(crate) async fn initialize(
        &self,
        series: &SeriesId,
        key: &NativeKvKey,
        custody: &impl GenerationCustody,
        encode: impl Fn(&GenerationEntry) -> Bytes,
        decode: impl Fn(&[u8]) -> Result<GenerationEntry, StoreError>,
    ) -> Result<(), StoreError> {
        retry_on_conflict(|| async {
            if self.read_decoded(key, &decode).await?.is_some() {
                return Err(StoreError::AlreadyInitialized);
            }
            let first = Generation::new(1).map_err(|_| StoreError::GenerationExhausted)?;
            let created_at = SystemTime::now();
            let entry = prepare(series, first, SealingUnits::ZERO, created_at, custody).await?;
            self.commit(key, 0, &encode(&entry)).await?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn current(
        &self,
        series: &SeriesId,
        key: &NativeKvKey,
        decode: impl Fn(&[u8]) -> Result<GenerationEntry, StoreError>,
    ) -> Result<GenerationEntry, StoreError> {
        let (_, current) = self.read_decoded(key, &decode).await?.ok_or(StoreError::Missing)?;
        if current.key_ref().series_id() != series {
            return Err(StoreError::Corrupt);
        }
        self.profile.inspect(&self.context, &self.scope).await?;
        Ok(current)
    }

    pub(crate) async fn reserve(
        &self,
        series: &SeriesId,
        key: &NativeKvKey,
        units: SealingUnits,
        custody: &impl GenerationCustody,
        encode: impl Fn(&GenerationEntry) -> Bytes,
        decode: impl Fn(&[u8]) -> Result<GenerationEntry, StoreError>,
    ) -> Result<(GenerationEntry, SealingUnits, NonZeroU64), StoreError> {
        if units == SealingUnits::ZERO || units > SealingUnits::SEAL_CAP {
            return Err(StoreError::Units);
        }
        retry_on_conflict(|| async {
            let (revision, mut current) = self.read_decoded(key, &decode).await?.ok_or(StoreError::Missing)?;
            if current.key_ref().series_id() != series {
                return Err(StoreError::Corrupt);
            }
            let reusable = custody
                .verify_for_reuse(current.key_ref(), current.wraps())
                .await
                .map_err(|error| StoreError::Custody(Box::new(error)))?;
            let now = SystemTime::now();
            // Check the old clock watermark even when a tier change requires rotation.
            let generation = if current.try_reserve(units, now)? && reusable {
                current
            } else {
                let successor = current.successor()?;
                prepare(series, successor, units, now, custody).await?
            };
            let revision = self.commit(key, revision.get(), &encode(&generation)).await?;
            Ok((generation, units, revision))
        })
        .await
    }

    pub(crate) async fn read_decoded(
        &self,
        key: &NativeKvKey,
        decode: &impl Fn(&[u8]) -> Result<GenerationEntry, StoreError>,
    ) -> Result<Option<(NonZeroU64, GenerationEntry)>, StoreError> {
        let Some(entry) = self.store.read_entry(key.as_str()).await? else {
            return Ok(None);
        };
        if entry.operation != kv::Operation::Put {
            return Err(StoreError::Tombstone);
        }
        let revision = NonZeroU64::new(entry.revision).ok_or(StoreError::Corrupt)?;
        Ok(Some((revision, decode(&entry.value)?)))
    }

    pub(crate) async fn commit(
        &self,
        key: &NativeKvKey,
        revision: u64,
        value: &Bytes,
    ) -> Result<NonZeroU64, StoreError> {
        let head = self.profile.inspect(&self.context, &self.scope).await?;
        let expected = NativeKvExpectation::from_sequences(revision, head)?;
        let update = NativeKvUpdate::new(&self.scope, key, value.clone(), expected, RECORD_LIMIT);
        Ok(conditional_native_kv_update(&self.context, update).await?)
    }
}

pub(crate) fn files_series_key(series: &SeriesId) -> Result<NativeKvKey, StoreError> {
    if !matches!(series.store(), StoreName::Object(store) if store.bucket().as_str() == FILES_OBJECT_BUCKET) {
        return Err(StoreError::Series);
    }
    Ok(NativeKvKey::new(series.to_string())?)
}

pub(crate) fn session_series_key(series: &SeriesId) -> Result<NativeKvKey, StoreError> {
    stream_series_key(series, SESSION_EVENTS_STREAM)
}

pub(crate) fn stream_series_key(series: &SeriesId, stream: &str) -> Result<NativeKvKey, StoreError> {
    if !matches!(series.store(), StoreName::Stream(name) if name.as_str() == stream)
        || !nkeys::KeyPair::from_public_key(series.tenant().as_str())
            .is_ok_and(|key| key.key_pair_type() == nkeys::KeyPairType::Account)
    {
        return Err(StoreError::Series);
    }
    Ok(NativeKvKey::new(series.to_string())?)
}

async fn prepare(
    series: &SeriesId,
    generation: Generation,
    units: SealingUnits,
    created_at: SystemTime,
    custody: &impl GenerationCustody,
) -> Result<GenerationEntry, StoreError> {
    let key_ref = DataKeyRef::new(series.clone(), generation);
    let wraps = custody
        .prepare(&key_ref)
        .await
        .map_err(|error| StoreError::Custody(Box::new(error)))?;
    validate_wraps(&wraps)?;
    verify(custody, &key_ref, &wraps).await?;
    Ok(GenerationEntry::new(
        key_ref,
        wraps,
        created_at,
        units,
        SystemTime::now(),
    )?)
}

async fn verify(custody: &impl GenerationCustody, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<(), StoreError> {
    custody
        .verify(key_ref, wraps)
        .await
        .map_err(|error| StoreError::Custody(Box::new(error)))
}

// Each retry creates an independent future. It must not borrow the callback
// across attempts, since the lease server moves queued requests between workers.
pub(crate) async fn retry_on_conflict<T, F>(mut attempt: impl FnMut() -> F) -> Result<T, StoreError>
where
    F: Future<Output = Result<T, StoreError>>,
{
    for _ in 0..MAX_CAS_ATTEMPTS {
        match attempt().await {
            Err(StoreError::Write(NativeKvCasError::Conflict)) => continue,
            result => return result,
        }
    }
    Err(StoreError::Contended)
}
