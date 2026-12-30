//! Narrow publisher for provider-journal `KeyUseDenied` invalidations.
//!
//! Boot-pinned to exactly one [`JournalStore`]. Reuses the protected Session
//! publisher privately so Session publication stays `SESSION_EVENTS`-only.

use async_nats::jetstream;
use trogon_sealing::SeriesId;

use crate::journal_generation::JournalStore;
use crate::session_invalidation::{ProtectedInvalidationError, ProtectedInvalidationPublisher};

/// Failure while binding or publishing a provider-journal sealing-key invalidation.
#[derive(Debug, thiserror::Error)]
pub enum JournalInvalidationPublisherError {
    #[error("only the boot-pinned provider journal stream series with a checksummed account NKey is supported")]
    Series,
    #[error("the sealing key invalidation stream does not meet its protected KV profile")]
    Configuration,
    #[error("the sealing key invalidation stream incarnation changed")]
    StreamChanged,
    #[error("the sealing key invalidation stream could not be inspected")]
    Stream(#[source] jetstream::context::GetStreamError),
    #[error("the sealing key invalidation bucket could not be opened")]
    Bucket(#[source] jetstream::context::KeyValueError),
    #[error("the sealing key invalidation could not be encoded")]
    Encode,
    #[error("the sealing key invalidation write was not acknowledged")]
    Write(#[source] async_nats::jetstream::kv::PutError),
}

impl From<ProtectedInvalidationError> for JournalInvalidationPublisherError {
    fn from(error: ProtectedInvalidationError) -> Self {
        match error {
            ProtectedInvalidationError::Series => Self::Series,
            ProtectedInvalidationError::Configuration => Self::Configuration,
            ProtectedInvalidationError::StreamChanged => Self::StreamChanged,
            ProtectedInvalidationError::Stream(error) => Self::Stream(error),
            ProtectedInvalidationError::Bucket(error) => Self::Bucket(error),
            ProtectedInvalidationError::Encode => Self::Encode,
            ProtectedInvalidationError::Write(error) => Self::Write(error),
        }
    }
}

/// Typed handle that can only publish `KeyUseDenied` for the boot-pinned journal store
/// against the operator-provisioned protected invalidation bucket.
#[derive(Clone)]
pub struct JournalInvalidationPublisher {
    journal: JournalStore,
    inner: ProtectedInvalidationPublisher,
}

impl std::fmt::Debug for JournalInvalidationPublisher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JournalInvalidationPublisher")
            .field("journal", &self.journal)
            .finish_non_exhaustive()
    }
}

impl JournalInvalidationPublisher {
    /// Opens the operator-provisioned bucket after verifying its protected
    /// profile. Never creates it. Production requires at least three replicas.
    pub async fn bind(
        context: jetstream::Context,
        journal: JournalStore,
    ) -> Result<Self, JournalInvalidationPublisherError> {
        Ok(Self {
            journal,
            inner: ProtectedInvalidationPublisher::bind(context).await?,
        })
    }

    /// Test/support binding that may lower the replica floor against a single-node JetStream.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn bind_with_replicas(
        context: jetstream::Context,
        journal: JournalStore,
        replicas: usize,
    ) -> Result<Self, JournalInvalidationPublisherError> {
        Ok(Self {
            journal,
            inner: ProtectedInvalidationPublisher::bind_with_replicas(context, replicas).await?,
        })
    }

    pub fn journal(&self) -> JournalStore {
        self.journal
    }

    /// Writes versioned `KEY_USE_DENIED` for `series` and returns the acknowledged
    /// revision. `series` must name the boot-pinned journal store. Fails closed when
    /// the profile weakens or the stream incarnation changes before or after the put,
    /// and when the put is not acknowledged.
    pub async fn publish_key_use_denied(&self, series: &SeriesId) -> Result<u64, JournalInvalidationPublisherError> {
        self.inner
            .publish_key_use_denied_for_stream(series, self.journal.as_str())
            .await
            .map_err(Into::into)
    }
}
