//! Operator provisioning for the protected sealing KV streams.
//!
//! Runtime readers bind an existing stream and never call these helpers. An
//! ordinary `create_key_value` for `SEALING_DATA_KEYS` sets `allow_rollup` and
//! leaves purge enabled, which fails the durable profile, so both streams are
//! created as JetStream stream configs that match their validators. An existing
//! stream is only validated: nothing is updated in place.

use std::num::NonZeroUsize;

use async_nats::jetstream::{
    self,
    context::CreateStreamError,
    stream::{Config, DiscardPolicy, RetentionPolicy, StorageType, Stream},
};
use trogon_nats::NatsToken;
use trogon_nats::jetstream::{NativeKvScope, is_create_stream_already_exists, is_get_stream_not_found};

use crate::generation_accounting::{MINIMUM_REPLICAS, SEALING_DATA_KEYS_BUCKET, is_durable};
use crate::session_invalidation::{HISTORY, MAX_AGE, SEALING_KEY_INVALIDATIONS_BUCKET, is_protected};

/// Failure while creating or validating a sealing KV stream.
#[derive(Debug, thiserror::Error)]
pub enum EnsureSealingStreamError {
    #[error("sealing stream provisioning requires at least {MINIMUM_REPLICAS} replicas")]
    Replicas,
    #[error("failed to create stream '{stream}'")]
    Create {
        stream: &'static str,
        #[source]
        source: CreateStreamError,
    },
    #[error("failed to get existing stream '{stream}'")]
    Get {
        stream: &'static str,
        #[source]
        source: async_nats::jetstream::context::GetStreamError,
    },
    #[error("stream '{stream}' does not meet its protected sealing profile")]
    ConfigMismatch { stream: &'static str },
}

/// Stream name for the durable `SEALING_DATA_KEYS` bucket.
pub const fn sealing_data_keys_stream_name() -> &'static str {
    "KV_SEALING_DATA_KEYS"
}

/// Stream name for the protected `SEALING_KEY_INVALIDATIONS` bucket.
pub const fn sealing_key_invalidations_stream_name() -> &'static str {
    "KV_SEALING_KEY_INVALIDATIONS"
}

/// Operator create config for `KV_SEALING_DATA_KEYS`.
///
/// Matches the durable sealing registry profile: file storage, limits
/// retention, discard-new, one message per subject, delete and purge denied,
/// and rollup disabled. Ordinary KV creation cannot express that profile.
pub fn sealing_data_keys_stream_config(replicas: NonZeroUsize) -> Config {
    Config {
        name: sealing_data_keys_stream_name().into(),
        subjects: vec![format!("$KV.{SEALING_DATA_KEYS_BUCKET}.>")],
        storage: StorageType::File,
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::New,
        max_messages_per_subject: 1,
        deny_delete: true,
        deny_purge: true,
        allow_rollup: false,
        allow_direct: true,
        num_replicas: replicas.get(),
        ..Default::default()
    }
}

/// Operator create config for `KV_SEALING_KEY_INVALIDATIONS`.
///
/// Matches the protected invalidation profile: history one, one-hour max age,
/// rollup enabled for KV replacement, purge allowed for history eviction, and
/// delete denied.
pub fn sealing_key_invalidations_stream_config(replicas: NonZeroUsize) -> Config {
    Config {
        name: sealing_key_invalidations_stream_name().into(),
        subjects: vec![format!("$KV.{SEALING_KEY_INVALIDATIONS_BUCKET}.>")],
        storage: StorageType::File,
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::New,
        max_messages_per_subject: HISTORY,
        max_age: MAX_AGE,
        deny_delete: true,
        deny_purge: false,
        allow_rollup: true,
        allow_direct: true,
        num_replicas: replicas.get(),
        ..Default::default()
    }
}

/// Creates `KV_SEALING_DATA_KEYS` when absent, or validates an existing stream.
///
/// Never updates an incompatible stream. Requires at least three replicas.
pub async fn ensure_sealing_data_keys_stream(
    js: &jetstream::Context,
    replicas: NonZeroUsize,
) -> Result<Stream, EnsureSealingStreamError> {
    ensure_sealing_stream(
        js,
        SealingStream::DataKeys,
        replicas,
        sealing_data_keys_stream_config(replicas),
    )
    .await
}

/// Creates `KV_SEALING_KEY_INVALIDATIONS` when absent, or validates an existing stream.
///
/// Never updates an incompatible stream. Requires at least three replicas.
pub async fn ensure_sealing_key_invalidations_stream(
    js: &jetstream::Context,
    replicas: NonZeroUsize,
) -> Result<Stream, EnsureSealingStreamError> {
    ensure_sealing_stream(
        js,
        SealingStream::KeyInvalidations,
        replicas,
        sealing_key_invalidations_stream_config(replicas),
    )
    .await
}

/// Provisions both protected sealing streams, data keys first.
pub async fn ensure_sealing_streams(
    js: &jetstream::Context,
    replicas: NonZeroUsize,
) -> Result<(Stream, Stream), EnsureSealingStreamError> {
    let data_keys = ensure_sealing_data_keys_stream(js, replicas).await?;
    let invalidations = ensure_sealing_key_invalidations_stream(js, replicas).await?;
    Ok((data_keys, invalidations))
}

#[derive(Clone, Copy)]
enum SealingStream {
    DataKeys,
    KeyInvalidations,
}

impl SealingStream {
    fn name(self) -> &'static str {
        match self {
            Self::DataKeys => sealing_data_keys_stream_name(),
            Self::KeyInvalidations => sealing_key_invalidations_stream_name(),
        }
    }

    fn matches(self, config: &Config, replicas: usize) -> bool {
        let Ok(bucket) = NatsToken::new(match self {
            Self::DataKeys => SEALING_DATA_KEYS_BUCKET,
            Self::KeyInvalidations => SEALING_KEY_INVALIDATIONS_BUCKET,
        }) else {
            return false;
        };
        let Ok(scope) = NativeKvScope::new(bucket) else {
            return false;
        };
        match self {
            Self::DataKeys => is_durable(config, &scope, replicas),
            Self::KeyInvalidations => is_protected(config, &scope, replicas),
        }
    }
}

async fn ensure_sealing_stream(
    js: &jetstream::Context,
    stream: SealingStream,
    replicas: NonZeroUsize,
    config: Config,
) -> Result<Stream, EnsureSealingStreamError> {
    if replicas.get() < MINIMUM_REPLICAS {
        return Err(EnsureSealingStreamError::Replicas);
    }
    match js.get_stream(stream.name()).await {
        Ok(existing) => return validated(stream, replicas.get(), existing),
        Err(source) if is_get_stream_not_found(&source) => {}
        Err(source) => {
            return Err(EnsureSealingStreamError::Get {
                stream: stream.name(),
                source,
            });
        }
    }
    let created = js.create_stream(config).await;
    settle_create(js, stream, replicas.get(), created).await
}

async fn settle_create(
    js: &jetstream::Context,
    stream: SealingStream,
    replicas: usize,
    created: Result<Stream, CreateStreamError>,
) -> Result<Stream, EnsureSealingStreamError> {
    match created {
        Ok(created) => {
            // Create can succeed as an in-place update against a weaker stream; refuse that.
            validated(stream, replicas, created)
        }
        Err(source) if is_create_stream_already_exists(&source) => {
            let existing = js
                .get_stream(stream.name())
                .await
                .map_err(|source| EnsureSealingStreamError::Get {
                    stream: stream.name(),
                    source,
                })?;
            validated(stream, replicas, existing)
        }
        Err(source) => Err(EnsureSealingStreamError::Create {
            stream: stream.name(),
            source,
        }),
    }
}

fn validated(stream: SealingStream, replicas: usize, existing: Stream) -> Result<Stream, EnsureSealingStreamError> {
    if !stream.matches(&existing.cached_info().config, replicas) {
        return Err(EnsureSealingStreamError::ConfigMismatch { stream: stream.name() });
    }
    Ok(existing)
}

#[cfg(test)]
mod tests;
