//! Narrow publisher for Session `KeyUseDenied` invalidations.
//!
//! Holds the protected `SEALING_KEY_INVALIDATIONS` store together with its
//! [`InvalidationProfile`] so every publication re-checks incarnation and the
//! replica floor. Callers never receive a raw KV write surface.

#[cfg(test)]
mod tests;

use async_nats::jetstream::{self, kv};
use buffa::{EnumValue, Message as _};
use nkeys::{KeyPair, KeyPairType};
use trogon_nats::{NatsToken, jetstream::NativeKvScope};
use trogon_sealing::{SeriesId, StoreName};
use trogonai_proto::sealing::v1::{SealingKeyInvalidation, SealingKeyInvalidationReason};

use super::constants::{MINIMUM_REPLICAS, SEALING_KEY_INVALIDATIONS_BUCKET, SESSION_EVENTS_STREAM};
use super::profile::{InvalidationProfile, ProfileError};

/// Failure while binding or publishing a Session sealing-key invalidation.
#[derive(Debug, thiserror::Error)]
pub enum ProtectedInvalidationError {
    #[error("only a checksummed account NKey series for the bound stream is supported")]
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
    Write(#[source] kv::PutError),
}

impl From<ProfileError> for ProtectedInvalidationError {
    fn from(error: ProfileError) -> Self {
        match error {
            ProfileError::Configuration => Self::Configuration,
            ProfileError::StreamChanged => Self::StreamChanged,
            ProfileError::Stream(error) => Self::Stream(error),
        }
    }
}

/// Typed handle that can only publish `KeyUseDenied` for an exact `SESSION_EVENTS`
/// series against the operator-provisioned protected invalidation bucket.
#[derive(Clone)]
pub struct ProtectedInvalidationPublisher {
    context: jetstream::Context,
    store: kv::Store,
    scope: NativeKvScope,
    profile: InvalidationProfile,
}

impl std::fmt::Debug for ProtectedInvalidationPublisher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProtectedInvalidationPublisher").finish_non_exhaustive()
    }
}

impl ProtectedInvalidationPublisher {
    /// Opens the operator-provisioned bucket after verifying its protected
    /// profile. Never creates it. Production requires at least three replicas.
    pub async fn bind(context: jetstream::Context) -> Result<Self, ProtectedInvalidationError> {
        Self::open(context, MINIMUM_REPLICAS).await
    }

    /// Test/support binding that may lower the replica floor against a single-node JetStream.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn bind_with_replicas(
        context: jetstream::Context,
        replicas: usize,
    ) -> Result<Self, ProtectedInvalidationError> {
        if replicas < 1 {
            return Err(ProtectedInvalidationError::Configuration);
        }
        Self::open(context, replicas).await
    }

    /// Writes versioned `KEY_USE_DENIED` for a Session `series` and returns the
    /// acknowledged revision. Fails closed when the profile weakens or the stream
    /// incarnation changes before or after the put, and when the put is not
    /// acknowledged.
    pub async fn publish_key_use_denied(&self, series: &SeriesId) -> Result<u64, ProtectedInvalidationError> {
        self.publish_key_use_denied_for_stream(series, SESSION_EVENTS_STREAM)
            .await
    }

    /// Writes versioned `KEY_USE_DENIED` for a series whose store token is
    /// `expected_stream`. Public Session publication stays `SESSION_EVENTS`-only;
    /// journal invalidation uses this privately with a boot-pinned journal stream.
    pub(crate) async fn publish_key_use_denied_for_stream(
        &self,
        series: &SeriesId,
        expected_stream: &str,
    ) -> Result<u64, ProtectedInvalidationError> {
        let key = series_key(series, expected_stream)?;
        let value = encode_key_use_denied()?;
        self.profile.inspect(&self.context, &self.scope).await?;
        let revision = self
            .store
            .put(key, value.into())
            .await
            .map_err(ProtectedInvalidationError::Write)?;
        self.profile.inspect(&self.context, &self.scope).await?;
        Ok(revision)
    }

    async fn open(context: jetstream::Context, replicas: usize) -> Result<Self, ProtectedInvalidationError> {
        #[cfg(not(any(test, feature = "test-support")))]
        if replicas < MINIMUM_REPLICAS {
            return Err(ProtectedInvalidationError::Configuration);
        }

        let bucket =
            NatsToken::new(SEALING_KEY_INVALIDATIONS_BUCKET).map_err(|_| ProtectedInvalidationError::Configuration)?;
        let scope = NativeKvScope::new(bucket).map_err(|_| ProtectedInvalidationError::Configuration)?;
        let profile = InvalidationProfile::bind(&context, &scope, replicas).await?;
        let store = context
            .get_key_value(SEALING_KEY_INVALIDATIONS_BUCKET)
            .await
            .map_err(ProtectedInvalidationError::Bucket)?;
        Ok(Self {
            context,
            store,
            scope,
            profile,
        })
    }
}

pub(crate) fn series_key(series: &SeriesId, expected_stream: &str) -> Result<String, ProtectedInvalidationError> {
    if !matches!(series.store(), StoreName::Stream(stream) if stream.as_str() == expected_stream) {
        return Err(ProtectedInvalidationError::Series);
    }
    if !KeyPair::from_public_key(series.tenant().as_str()).is_ok_and(|key| key.key_pair_type() == KeyPairType::Account)
    {
        return Err(ProtectedInvalidationError::Series);
    }
    Ok(series.to_string())
}

fn encode_key_use_denied() -> Result<Vec<u8>, ProtectedInvalidationError> {
    let encoded = SealingKeyInvalidation {
        reason: EnumValue::from(SealingKeyInvalidationReason::KeyUseDenied),
    }
    .encode_to_vec();
    if encoded.is_empty() {
        return Err(ProtectedInvalidationError::Encode);
    }
    Ok(encoded)
}
