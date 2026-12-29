//! Session-only sealing-key invalidation publisher for ADR 0083 Decision 7.
//!
//! Wraps key-custody's [`ProtectedInvalidationPublisher`] so production custody
//! can publish one versioned `SealingKeyInvalidation` under the exact trusted
//! `{tenant}.SESSION_EVENTS` series key. The publisher never creates the
//! bucket, never logs key material, and treats a missing acknowledgement as
//! failure. Startup and watch wiring stay with the parent composition.

#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_nats::jetstream;
use async_trait::async_trait;
use trogon_key_custody::{ProtectedInvalidationError, ProtectedInvalidationPublisher};
use trogon_sealing::SeriesId;

/// Why a Session invalidation could not be durably published.
#[derive(Debug, thiserror::Error)]
pub enum SessionInvalidationPublishError {
    #[error("only the trusted SESSION_EVENTS series is supported")]
    Series,
    #[error("the sealing key invalidation stream does not meet its protected KV profile")]
    Configuration,
    #[error("the sealing key invalidation stream incarnation changed")]
    StreamChanged,
    #[error("the sealing key invalidation bucket could not be opened")]
    Bucket(#[source] jetstream::context::KeyValueError),
    #[error("the sealing key invalidation stream could not be inspected")]
    Stream(#[source] jetstream::context::GetStreamError),
    #[error("the sealing key invalidation could not be encoded")]
    Encode,
    #[error("the sealing key invalidation write was not acknowledged")]
    Write(#[source] async_nats::jetstream::kv::PutError),
}

impl From<ProtectedInvalidationError> for SessionInvalidationPublishError {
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

/// Crate-private publication port so unit fixtures can record or omit writes.
#[async_trait]
pub(crate) trait SessionInvalidationPublish: Send + Sync {
    /// Writes `KEY_USE_DENIED` for `series` and returns the acknowledged revision.
    async fn publish_key_use_denied(&self, series: &SeriesId) -> Result<u64, SessionInvalidationPublishError>;
}

pub(crate) type SessionInvalidationSink = Arc<dyn SessionInvalidationPublish>;

/// Production publisher bound to one existing protected `SEALING_KEY_INVALIDATIONS` store.
#[derive(Clone, Debug)]
pub struct SessionInvalidationPublisher {
    inner: ProtectedInvalidationPublisher,
}

impl SessionInvalidationPublisher {
    /// Opens the operator-provisioned bucket after verifying its protected profile.
    /// Never creates it. Production requires at least three replicas.
    pub async fn bind(context: jetstream::Context) -> Result<Self, SessionInvalidationPublishError> {
        Ok(Self {
            inner: ProtectedInvalidationPublisher::bind(context).await?,
        })
    }

    /// Test binding that may lower the replica floor against a single-node JetStream.
    #[cfg(test)]
    pub(crate) async fn bind_with_replicas(
        context: jetstream::Context,
        replicas: usize,
    ) -> Result<Self, SessionInvalidationPublishError> {
        Ok(Self {
            inner: ProtectedInvalidationPublisher::bind_with_replicas(context, replicas).await?,
        })
    }
}

#[async_trait]
impl SessionInvalidationPublish for SessionInvalidationPublisher {
    async fn publish_key_use_denied(&self, series: &SeriesId) -> Result<u64, SessionInvalidationPublishError> {
        Ok(self.inner.publish_key_use_denied(series).await?)
    }
}

/// Test-only no-op so fixtures can exercise custody without a JetStream publisher.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NoSessionInvalidation;

#[cfg(test)]
#[async_trait]
impl SessionInvalidationPublish for NoSessionInvalidation {
    async fn publish_key_use_denied(&self, _: &SeriesId) -> Result<u64, SessionInvalidationPublishError> {
        Ok(1)
    }
}
