//! Independently governed restore epoch for relay journal recovery.
//!
//! The epoch authority must live outside the journal's restore set. A
//! journal restored from an older snapshot carries an older epoch and is
//! refused before it can authorize a send.

use async_nats::jetstream::{self, kv};

/// KV bucket holding the relay restore fence.
pub const RESTORE_FENCE_BUCKET: &str = "CONNECTOR_RELAY_RESTORE_FENCE";
/// Key of the restore fence inside its bucket.
pub const RESTORE_FENCE_KEY: &str = "restore-fence";

/// Monotonic epoch used to fence journal state restored from an older
/// snapshot.
#[derive(Clone, Debug)]
pub struct RestoreFence {
    bucket: kv::Store,
    key: String,
}

impl RestoreFence {
    /// Uses `bucket` for the fence, defaulting to [`RESTORE_FENCE_KEY`].
    pub fn new(bucket: kv::Store) -> Self {
        Self {
            bucket,
            key: RESTORE_FENCE_KEY.to_owned(),
        }
    }

    /// Opens an initialized fence in the operator-managed JetStream context.
    ///
    /// That context must be governed independently of the journal history
    /// restore set. An uninitialized, expiring, or asynchronously persisted
    /// bucket fails closed.
    pub async fn open(context: &jetstream::Context) -> Result<Self, RestoreFenceError> {
        let bucket = context
            .get_key_value(RESTORE_FENCE_BUCKET)
            .await
            .map_err(RestoreFenceError::Bucket)?;
        let config = &bucket.stream.cached_info().config;
        if config.storage != jetstream::stream::StorageType::File
            || config.persist_mode == Some(jetstream::stream::PersistenceMode::Async)
            || !config.max_age.is_zero()
            || config.allow_message_ttl
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        {
            return Err(RestoreFenceError::UnsafeBucket);
        }
        let fence = Self::new(bucket);
        fence.current().await?;
        Ok(fence)
    }

    /// Returns the current epoch after the owning authority initializes it.
    pub async fn current(&self) -> Result<u64, RestoreFenceError> {
        let Some(entry) = self
            .bucket
            .entry(self.key.clone())
            .await
            .map_err(RestoreFenceError::Read)?
        else {
            return Err(RestoreFenceError::Uninitialized);
        };
        decode_epoch(&entry.value)
    }

    /// Advances the fence and returns the new epoch.
    ///
    /// Operators must advance before reopening admission after a restore.
    pub async fn advance(&self) -> Result<u64, RestoreFenceError> {
        for _ in 0..16 {
            let entry = self
                .bucket
                .entry(self.key.clone())
                .await
                .map_err(RestoreFenceError::Read)?;
            let current = match entry.as_ref() {
                Some(entry) => decode_epoch(&entry.value)?,
                None => 0,
            };
            let next = current.checked_add(1).ok_or(RestoreFenceError::Exhausted)?;
            let value = next.to_be_bytes().to_vec().into();
            let result = match entry {
                Some(entry) => self
                    .bucket
                    .update(&self.key, value, entry.revision)
                    .await
                    .map(|_| ())
                    .map_err(RestoreFenceUpdate::Update),
                None => self
                    .bucket
                    .create(&self.key, value)
                    .await
                    .map(|_| ())
                    .map_err(RestoreFenceUpdate::Create),
            };
            match result {
                Ok(()) => return Ok(next),
                Err(RestoreFenceUpdate::Update(source)) if source.kind() == kv::UpdateErrorKind::WrongLastRevision => {}
                Err(RestoreFenceUpdate::Create(source)) if source.kind() == kv::CreateErrorKind::AlreadyExists => {}
                Err(RestoreFenceUpdate::Update(source)) => {
                    return Err(RestoreFenceError::Update(source));
                }
                Err(RestoreFenceUpdate::Create(source)) => {
                    return Err(RestoreFenceError::Create(source));
                }
            }
        }
        Err(RestoreFenceError::Contended)
    }
}

enum RestoreFenceUpdate {
    Update(kv::UpdateError),
    Create(kv::CreateError),
}

fn decode_epoch(value: &[u8]) -> Result<u64, RestoreFenceError> {
    let bytes: [u8; 8] = value.try_into().map_err(|_| RestoreFenceError::CorruptValue)?;
    let epoch = u64::from_be_bytes(bytes);
    if epoch == 0 {
        return Err(RestoreFenceError::CorruptValue);
    }
    Ok(epoch)
}

/// Why the restore fence could not be read or advanced.
#[derive(Debug, thiserror::Error)]
pub enum RestoreFenceError {
    #[error("could not open the restore-fence bucket: {0}")]
    Bucket(#[source] jetstream::context::KeyValueError),
    #[error("the restore fence requires a durable local bucket without expiry")]
    UnsafeBucket,
    #[error("the restore fence has not been initialized")]
    Uninitialized,
    #[error("could not read the restore fence: {0}")]
    Read(#[source] kv::EntryError),
    #[error("could not update the restore fence: {0}")]
    Update(#[source] kv::UpdateError),
    #[error("could not create the restore fence: {0}")]
    Create(#[source] kv::CreateError),
    #[error("the restore fence is not a 64-bit epoch")]
    CorruptValue,
    #[error("the restore fence is exhausted")]
    Exhausted,
    #[error("the restore fence stayed contended")]
    Contended,
}
