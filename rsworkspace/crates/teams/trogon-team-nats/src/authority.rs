use std::{num::NonZeroUsize, time::Duration};

use async_nats::jetstream::{self, kv, stream};
use trogon_nats::{
    NatsToken,
    jetstream::{NativeKvScope, StrictNativeKvStore},
};
use trogon_team_service::TeamServiceError;

use crate::profile::isolated;

use crate::constants::{TEAM_ACP_SESSIONS, TEAM_DIRECTORY, TEAM_TOOL_GRANTS, TEAM_TOOL_OPERATIONS, VALUE_LIMIT};

/// Read the leader's current value. A direct read from a replica could still see a revoked grant.
pub(crate) struct Authority(StrictNativeKvStore);

impl Authority {
    pub(crate) async fn open(js: &jetstream::Context, bucket: &str) -> Result<Self, TeamServiceError> {
        let name = NatsToken::new(bucket).map_err(|_| TeamServiceError::InvalidInput)?;
        let scope = NativeKvScope::new(name).map_err(|_| TeamServiceError::InvalidInput)?;
        let limit = NonZeroUsize::new(VALUE_LIMIT).ok_or(TeamServiceError::InvalidInput)?;
        let reader = StrictNativeKvStore::new(js.clone(), scope, limit, Duration::from_secs(5))
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        let authority = Self(reader);
        authority.validate(&authority.0.bucket().stream.cached_info().config)?;
        Ok(authority)
    }

    pub(crate) fn bucket(&self) -> &kv::Store {
        self.0.bucket()
    }

    fn validate(&self, config: &stream::Config) -> Result<(), TeamServiceError> {
        let bucket = self.0.bucket();
        // A global eviction or an expired marker would reopen a retired key.
        if matches!(
            bucket.name.as_str(),
            TEAM_ACP_SESSIONS | TEAM_DIRECTORY | TEAM_TOOL_GRANTS | TEAM_TOOL_OPERATIONS
        ) && (config.subject_delete_marker_ttl.is_some()
            || config.discard_new_per_subject
            || (config.discard == stream::DiscardPolicy::Old && (config.max_messages > 0 || config.max_bytes > 0)))
        {
            return Err(TeamServiceError::Unavailable);
        }
        if config.name != bucket.stream_name
            || config.subjects != [format!("$KV.{}.>", bucket.name)]
            || !isolated(config)
            || config.storage != stream::StorageType::File
            || config.persist_mode == Some(stream::PersistenceMode::Async)
            || config.retention != stream::RetentionPolicy::Limits
            || !config.deny_delete
            || !config.max_age.is_zero()
            || config.allow_message_ttl
            || config.allow_message_counter
            || config.sealed
            || config.no_ack
        {
            return Err(TeamServiceError::Unavailable);
        }
        Ok(())
    }

    /// Leader stream head for the open handle, or Unavailable if the stream was replaced.
    pub(crate) async fn stream_head(&self) -> Result<u64, TeamServiceError> {
        Ok(self.inspect().await?.state.last_sequence)
    }

    async fn inspect(&self) -> Result<stream::Info, TeamServiceError> {
        let current = self
            .0
            .bucket()
            .stream
            .get_info()
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        // Pin the stream opened by this handle. A replacement may reuse
        // the same key, revision and payload as a previously issued grant.
        if current.created != self.bucket().stream.cached_info().created {
            return Err(TeamServiceError::Unavailable);
        }
        self.validate(&current.config)?;
        Ok(current)
    }

    pub(crate) async fn read(&self, key: &str) -> Result<Option<kv::Entry>, TeamServiceError> {
        let entry = self.read_revision(key).await?;
        Ok(entry.filter(|entry| entry.operation == kv::Operation::Put))
    }

    /// Leader entry including retained delete markers. Put-only callers use [`Self::read`].
    pub(crate) async fn read_revision(&self, key: &str) -> Result<Option<kv::Entry>, TeamServiceError> {
        self.inspect().await?;
        self.0.read_entry(key).await.map_err(|_| TeamServiceError::Unavailable)
    }
}
