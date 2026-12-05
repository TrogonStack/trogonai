//! JetStream-backed broker streams and the KV restore fence.
//!
//! Acquisition and custody events are authoritative in JetStream. KV holds
//! only the restore fence: a monotonic epoch that lets a restarted process
//! discard publication rights recovered from an earlier lifetime.

use async_nats::jetstream::{self, kv};
use trogon_decider_nats::{
    JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, ensure_bucket,
    ensure_stream, require_protected_history, subject_current_position,
};
use trogonai_proto::secrets::broker::custody::v1alpha1::CustodyOperationRef;
use trogonai_proto::secrets::broker::v1alpha1::AcquisitionRef;

use super::ports::RestoreFencePort;

/// JetStream stream holding acquisition events.
pub const ACQUISITION_STREAM: &str = "SECRETS_BROKER_ACQUISITION";
/// Subject prefix for acquisition events.
pub const ACQUISITION_SUBJECT_PREFIX: &str = "secrets.broker.acquisition";
/// JetStream stream holding custody operation events.
pub const CUSTODY_STREAM: &str = "SECRETS_BROKER_CUSTODY";
/// Subject prefix for custody operation events.
pub const CUSTODY_SUBJECT_PREFIX: &str = "secrets.broker.custody";
/// KV bucket holding the broker restore fence.
pub const RESTORE_FENCE_BUCKET: &str = "SECRETS_BROKER_RESTORE_FENCE";
/// Key of the restore fence inside its bucket.
pub const RESTORE_FENCE_KEY: &str = "restore-fence";

/// Why a broker stream identifier cannot be built.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BrokerStreamIdError {
    #[error("the acquisition reference is missing a required field")]
    MissingField,
    #[error("the acquisition id is not a SHA-256 digest")]
    InvalidAcquisitionId,
}

/// Builds the stable stream id for one acquisition.
///
/// The tenant, execution project and digest are hex encoded so the id is a
/// single NATS-safe token sequence regardless of the source identifier syntax.
pub fn acquisition_stream_id(reference: &AcquisitionRef) -> Result<String, BrokerStreamIdError> {
    let tenant = reference
        .tenant_id
        .as_option()
        .ok_or(BrokerStreamIdError::MissingField)?;
    let project = reference
        .resource_parent
        .as_option()
        .and_then(|parent| parent.project_id.as_option())
        .ok_or(BrokerStreamIdError::MissingField)?;
    let acquisition = reference
        .acquisition_id
        .as_option()
        .ok_or(BrokerStreamIdError::MissingField)?;
    if acquisition.sha256.len() != 32 {
        return Err(BrokerStreamIdError::InvalidAcquisitionId);
    }
    Ok(format!(
        "{}.{}.{}",
        hex(tenant.value.as_bytes()),
        hex(project.value.as_bytes()),
        hex(&acquisition.sha256)
    ))
}

/// Builds the stable stream id for one custody operation.
pub fn custody_stream_id(operation: &CustodyOperationRef) -> Result<String, BrokerStreamIdError> {
    let acquisition = operation
        .acquisition_ref
        .as_option()
        .ok_or(BrokerStreamIdError::MissingField)?;
    operation
        .credential_operation_id
        .as_option()
        .ok_or(BrokerStreamIdError::MissingField)?;
    acquisition_stream_id(acquisition)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

/// Subject resolver for acquisition streams.
#[derive(Clone, Debug)]
pub struct AcquisitionSubjects {
    scope: SubjectScope,
}

impl AcquisitionSubjects {
    /// Creates the resolver over the broker acquisition subject subtree.
    pub fn new() -> Result<Self, trogon_decider_nats::SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(ACQUISITION_SUBJECT_PREFIX)?,
        })
    }
}

/// Subject resolver for custody operation streams.
#[derive(Clone, Debug)]
pub struct CustodySubjects {
    scope: SubjectScope,
}

impl CustodySubjects {
    /// Creates the resolver over the broker custody subject subtree.
    pub fn new() -> Result<Self, trogon_decider_nats::SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(CUSTODY_SUBJECT_PREFIX)?,
        })
    }
}

/// Why a broker subject could not be resolved.
#[derive(Debug, thiserror::Error)]
pub enum BrokerSubjectError {
    #[error("invalid broker subject: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("could not read the broker subject position: {0}")]
    Position(#[from] StreamStoreError),
}

impl StreamSubjectResolver<str> for AcquisitionSubjects {
    type Error = BrokerSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("{}{stream_id}", self.scope.as_prefix()))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

impl StreamSubjectResolver<str> for CustodySubjects {
    type Error = BrokerSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("{}{stream_id}", self.scope.as_prefix()))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

/// The acquisition event store.
pub type AcquisitionStore = JetStreamStore<AcquisitionSubjects>;
/// The custody operation event store.
pub type CustodyStore = JetStreamStore<CustodySubjects>;

/// History stream names used by the broker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrokerStoreConfig {
    pub acquisition_stream: String,
    pub custody_stream: String,
}

impl Default for BrokerStoreConfig {
    fn default() -> Self {
        Self {
            acquisition_stream: ACQUISITION_STREAM.to_owned(),
            custody_stream: CUSTODY_STREAM.to_owned(),
        }
    }
}

/// The broker's JetStream stores.
#[derive(Clone)]
pub struct BrokerStores {
    pub acquisition: AcquisitionStore,
    pub custody: CustodyStore,
}

impl BrokerStores {
    /// Opens or creates the broker event streams and their snapshot buckets.
    pub async fn open(jetstream: jetstream::Context, config: BrokerStoreConfig) -> Result<Self, BrokerStoreError> {
        let acquisition_name = config.acquisition_stream;
        let custody_name = config.custody_stream;
        let acquisition_stream = ensure_stream(
            &jetstream,
            jetstream::stream::Config {
                name: acquisition_name.clone(),
                subjects: vec![format!("{ACQUISITION_SUBJECT_PREFIX}.>")],
                allow_atomic_publish: true,
                deny_delete: true,
                deny_purge: true,
                ..Default::default()
            },
        )
        .await?;
        require_protected_history(&acquisition_stream.cached_info().config)?;
        let custody_stream = ensure_stream(
            &jetstream,
            jetstream::stream::Config {
                name: custody_name.clone(),
                subjects: vec![format!("{CUSTODY_SUBJECT_PREFIX}.>")],
                allow_atomic_publish: true,
                deny_delete: true,
                deny_purge: true,
                ..Default::default()
            },
        )
        .await?;
        require_protected_history(&custody_stream.cached_info().config)?;
        let acquisition = JetStreamStore::builder(
            jetstream.clone(),
            acquisition_stream,
            ensure_bucket(
                &jetstream,
                kv::Config {
                    bucket: format!("{acquisition_name}_SNAPSHOTS"),
                    ..Default::default()
                },
            )
            .await?,
        )
        .with_subject_resolver(AcquisitionSubjects::new()?);
        let custody = JetStreamStore::builder(
            jetstream.clone(),
            custody_stream,
            ensure_bucket(
                &jetstream,
                kv::Config {
                    bucket: format!("{custody_name}_SNAPSHOTS"),
                    ..Default::default()
                },
            )
            .await?,
        )
        .with_subject_resolver(CustodySubjects::new()?);
        Ok(Self { acquisition, custody })
    }
}

/// Why the broker stores could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum BrokerStoreError {
    #[error("could not open a broker stream: {0}")]
    Stream(#[from] trogon_decider_nats::EnsureStreamError),
    #[error("broker stream does not preserve its event history")]
    History(#[from] trogon_decider_nats::ProtectedHistoryError),
    #[error("could not open a broker KV bucket: {0}")]
    Bucket(#[from] trogon_decider_nats::EnsureBucketError),
    #[error("invalid broker subject scope: {0}")]
    Scope(#[from] trogon_decider_nats::SubjectScopeError),
}

/// Monotonic epoch used to discard publication rights after a restore.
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
    /// That context is kept outside the broker history restore set.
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
    /// Concurrent advances are retried so each caller observes a distinct
    /// epoch. Callers must advance before reopening admission after a restore.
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

impl RestoreFencePort for RestoreFence {
    type Error = RestoreFenceError;

    async fn current(&self) -> Result<u64, Self::Error> {
        RestoreFence::current(self).await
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

#[cfg(test)]
mod tests;
