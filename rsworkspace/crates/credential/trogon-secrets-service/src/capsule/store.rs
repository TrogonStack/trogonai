use std::future::Future;
use std::time::Duration;

use async_nats::jetstream::{self, kv, stream::RetentionPolicy};

use super::CAPSULE_MAX_LIFETIME;

/// The operator-managed bucket that holds sealed capsules. It is never
/// created by the service: an operator must provision it with the durability
/// and history rules [`JetStreamCapsuleStore::open`] checks.
pub const CAPSULE_BUCKET: &str = "SECRETS_TRANSACTION_CAPSULES";

/// The shortest bucket `max_age` accepted for capsules. It is the ten-minute
/// capsule lifetime plus one minute of clock/cleanup slack, so the bucket
/// cannot expire a capsule before its own exact expiry.
pub const CAPSULE_BUCKET_MIN_MAX_AGE: Duration = CAPSULE_MAX_LIFETIME.saturating_add(Duration::from_secs(60));

/// A capsule value that has already crossed the custody encryption boundary.
///
/// The store never accepts a verifier or a plaintext record, so no caller can
/// put one into JetStream by accident.
#[derive(Clone, Eq, PartialEq)]
pub struct SealedCapsule(Vec<u8>);

impl SealedCapsule {
    pub(crate) fn new(bytes: Vec<u8>) -> Result<Self, SealedCapsuleError> {
        if bytes.is_empty() {
            return Err(SealedCapsuleError);
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for SealedCapsule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SealedCapsule").field(&"<sealed>").finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("sealed capsule must not be empty")]
pub struct SealedCapsuleError;

/// One sealed capsule read at the revision that makes its consume atomic.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredCapsule {
    revision: u64,
    sealed: SealedCapsule,
}

impl StoredCapsule {
    pub fn new(revision: u64, sealed: SealedCapsule) -> Self {
        Self { revision, sealed }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn sealed(&self) -> &SealedCapsule {
        &self.sealed
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CapsuleStoreError {
    #[error("capsule store is unavailable")]
    Unavailable,
    #[error("capsule reference already exists")]
    AlreadyExists,
    #[error("capsule store rejected the key or value")]
    Invalid,
}

/// The protected-storage port for sealed capsules.
///
/// `create` must be atomic and fail when the reference exists. `read` returns
/// the current revision. `delete_if_revision` must delete only when that exact
/// revision is still current, which is what gives one consume the win.
pub trait CapsuleStore: Send + Sync + Clone + 'static {
    fn create(
        &self,
        capsule_ref: &str,
        sealed: &SealedCapsule,
    ) -> impl Future<Output = Result<(), CapsuleStoreError>> + Send;

    fn read(&self, capsule_ref: &str) -> impl Future<Output = Result<Option<StoredCapsule>, CapsuleStoreError>> + Send;

    fn delete_if_revision(
        &self,
        capsule_ref: &str,
        revision: u64,
    ) -> impl Future<Output = Result<bool, CapsuleStoreError>> + Send;
}

/// A JetStream KV [`CapsuleStore`] that only ever handles sealed values.
#[derive(Clone)]
pub struct JetStreamCapsuleStore {
    bucket: kv::Store,
}

impl JetStreamCapsuleStore {
    /// Opens the operator-managed [`CAPSULE_BUCKET`] and refuses a bucket that
    /// would weaken custody: memory storage, retained history, early expiry,
    /// mirrors/sources, asynchronous persistence, or direct deletion. KV
    /// itself requires rollup for its purge operation, so publish permissions
    /// must keep other clients off the bucket's subjects.
    pub async fn open(context: &jetstream::Context) -> Result<Self, JetStreamCapsuleStoreError> {
        let bucket = context
            .get_key_value(CAPSULE_BUCKET)
            .await
            .map_err(JetStreamCapsuleStoreError::Bucket)?;
        validate_bucket_config(&bucket.stream.cached_info().config)?;
        Ok(Self { bucket })
    }

    pub fn from_bucket(bucket: kv::Store) -> Self {
        Self { bucket }
    }
}

pub(super) fn validate_bucket_config(config: &jetstream::stream::Config) -> Result<(), JetStreamCapsuleStoreError> {
    let unsafe_config = config.storage != jetstream::stream::StorageType::File
        || config.persist_mode == Some(jetstream::stream::PersistenceMode::Async)
        || config.retention != RetentionPolicy::Limits
        || !config.deny_delete
        || config.no_ack
        || config.sealed
        || config.allow_message_ttl
        || config.allow_message_counter
        || config.subject_transform.is_some()
        || config.max_messages_per_subject != 1
        || config.num_replicas == 0
        || !(config.max_age.is_zero() || config.max_age >= CAPSULE_BUCKET_MIN_MAX_AGE)
        || config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty());
    if unsafe_config {
        return Err(JetStreamCapsuleStoreError::UnsafeBucket);
    }
    Ok(())
}

impl CapsuleStore for JetStreamCapsuleStore {
    async fn create(&self, capsule_ref: &str, sealed: &SealedCapsule) -> Result<(), CapsuleStoreError> {
        self.bucket
            .create(capsule_ref, sealed.as_bytes().to_vec().into())
            .await
            .map(|_| ())
            .map_err(|error| match error.kind() {
                kv::CreateErrorKind::AlreadyExists => CapsuleStoreError::AlreadyExists,
                kv::CreateErrorKind::InvalidKey => CapsuleStoreError::Invalid,
                _ => CapsuleStoreError::Unavailable,
            })
    }

    async fn read(&self, capsule_ref: &str) -> Result<Option<StoredCapsule>, CapsuleStoreError> {
        match self.bucket.entry(capsule_ref).await {
            Ok(Some(entry)) if entry.operation == kv::Operation::Put => {
                let sealed = SealedCapsule::new(entry.value.to_vec()).map_err(|_| CapsuleStoreError::Invalid)?;
                Ok(Some(StoredCapsule::new(entry.revision, sealed)))
            }
            Ok(_) => Ok(None),
            Err(error) if error.kind() == kv::EntryErrorKind::InvalidKey => Err(CapsuleStoreError::Invalid),
            Err(_) => Err(CapsuleStoreError::Unavailable),
        }
    }

    async fn delete_if_revision(&self, capsule_ref: &str, revision: u64) -> Result<bool, CapsuleStoreError> {
        match self.bucket.delete_expect_revision(capsule_ref, Some(revision)).await {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(false),
            Err(error) if error.kind() == kv::UpdateErrorKind::InvalidKey => Err(CapsuleStoreError::Invalid),
            Err(_) => Err(CapsuleStoreError::Unavailable),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JetStreamCapsuleStoreError {
    #[error("could not open the capsule bucket: {0}")]
    Bucket(#[source] jetstream::context::KeyValueError),
    #[error("the capsule bucket does not preserve sealed capsules safely")]
    UnsafeBucket,
}
