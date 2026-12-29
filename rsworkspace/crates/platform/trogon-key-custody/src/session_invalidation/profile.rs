use std::time::Duration;

use async_nats::jetstream::{
    Context,
    stream::{Config, DiscardPolicy, Info, PersistenceMode, RetentionPolicy, StorageType},
};
use trogon_nats::jetstream::NativeKvScope;

use super::constants::{HISTORY, MAX_AGE};

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProfileError {
    #[error("the sealing key invalidation stream does not meet its protected KV profile")]
    Configuration,
    #[error("the sealing key invalidation stream incarnation changed")]
    StreamChanged,
    #[error("the sealing key invalidation stream could not be inspected")]
    Stream(#[source] async_nats::jetstream::context::GetStreamError),
}

#[derive(Clone)]
pub(crate) struct InvalidationProfile {
    replicas: usize,
    incarnation: i128,
}

impl InvalidationProfile {
    pub(crate) async fn bind(context: &Context, scope: &NativeKvScope, replicas: usize) -> Result<Self, ProfileError> {
        let info = inspect_stream(context, scope, replicas).await?;
        Ok(Self {
            replicas,
            incarnation: info.created.unix_timestamp_nanos(),
        })
    }

    pub(crate) async fn inspect(&self, context: &Context, scope: &NativeKvScope) -> Result<u64, ProfileError> {
        let info = inspect_stream(context, scope, self.replicas).await?;
        if info.created.unix_timestamp_nanos() != self.incarnation {
            return Err(ProfileError::StreamChanged);
        }
        Ok(info.state.last_sequence)
    }
}

async fn inspect_stream(context: &Context, scope: &NativeKvScope, replicas: usize) -> Result<Info, ProfileError> {
    let stream = context.get_stream(scope.stream()).await.map_err(ProfileError::Stream)?;
    let info = stream.cached_info();
    if !is_protected(&info.config, scope, replicas) || info.mirror.is_some() || !info.sources.is_empty() {
        return Err(ProfileError::Configuration);
    }
    Ok(info.clone())
}

/// Topology required of operator-provisioned `SEALING_KEY_INVALIDATIONS`.
pub(crate) fn is_protected(config: &Config, scope: &NativeKvScope, replicas: usize) -> bool {
    config.name == scope.stream()
        && config.subjects == [format!("$KV.{}.>", scope.bucket())]
        && config.storage == StorageType::File
        && config.num_replicas >= replicas
        && config.retention == RetentionPolicy::Limits
        && config.discard == DiscardPolicy::New
        && config.max_messages_per_subject == HISTORY
        && !config.discard_new_per_subject
        && config.max_messages <= 0
        && config.max_bytes <= 0
        && config.max_age == MAX_AGE
        && !config.allow_message_ttl
        && config.subject_delete_marker_ttl.is_none()
        && config.deny_delete
        && !config.deny_purge
        && config.allow_rollup
        && !config.sealed
        && !config.no_ack
        && config.persist_mode.unwrap_or_default() == PersistenceMode::Default
        && config.subject_transform.is_none()
        && config.republish.is_none()
        && config.mirror.is_none()
        && config.sources.as_deref().is_none_or(<[_]>::is_empty)
        && !config.allow_message_schedules
        && !config.allow_message_counter
        && config.max_age > Duration::ZERO
}
