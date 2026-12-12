use std::time::Duration;

use async_nats::jetstream::{
    Context,
    stream::{Config, DiscardPolicy, Info, PersistenceMode, RetentionPolicy, StorageType},
};
use trogon_nats::jetstream::NativeKvScope;

use super::FilesGenerationError;
use super::constants::RECORD_LIMIT;

#[derive(Clone)]
pub(super) struct RegistryProfile {
    replicas: usize,
    incarnation: i128,
}

impl RegistryProfile {
    pub(super) async fn bind(
        context: &Context,
        scope: &NativeKvScope,
        replicas: usize,
    ) -> Result<Self, FilesGenerationError> {
        let info = inspect_stream(context, scope, replicas).await?;
        Ok(Self {
            replicas,
            incarnation: info.created.unix_timestamp_nanos(),
        })
    }

    pub(super) async fn inspect(&self, context: &Context, scope: &NativeKvScope) -> Result<u64, FilesGenerationError> {
        let info = inspect_stream(context, scope, self.replicas).await?;
        if info.created.unix_timestamp_nanos() != self.incarnation {
            return Err(FilesGenerationError::StreamChanged);
        }
        Ok(info.state.last_sequence)
    }
}

async fn inspect_stream(
    context: &Context,
    scope: &NativeKvScope,
    replicas: usize,
) -> Result<Info, FilesGenerationError> {
    let stream = context
        .get_stream(scope.stream())
        .await
        .map_err(FilesGenerationError::Stream)?;
    let info = stream.cached_info();
    if !is_durable(&info.config, scope, replicas) || info.mirror.is_some() || !info.sources.is_empty() {
        return Err(FilesGenerationError::Configuration);
    }
    Ok(info.clone())
}

pub(super) fn is_durable(config: &Config, scope: &NativeKvScope, replicas: usize) -> bool {
    config.name == scope.stream()
        && config.subjects == [format!("$KV.{}.>", scope.bucket())]
        && config.storage == StorageType::File
        && config.num_replicas >= replicas
        && config.retention == RetentionPolicy::Limits
        && config.discard == DiscardPolicy::New
        && config.max_messages_per_subject == 1
        && !config.discard_new_per_subject
        && config.max_messages <= 0
        && config.max_bytes <= 0
        && (config.max_message_size <= 0
            || usize::try_from(config.max_message_size).is_ok_and(|limit| limit >= RECORD_LIMIT.get()))
        && config.max_age == Duration::ZERO
        && !config.allow_message_ttl
        && config.subject_delete_marker_ttl.is_none()
        && config.deny_delete
        && config.deny_purge
        && !config.allow_rollup
        && !config.sealed
        && !config.no_ack
        && config.persist_mode.unwrap_or_default() == PersistenceMode::Default
        && config.subject_transform.is_none()
        && config.republish.is_none()
        && config.mirror.is_none()
        && config.sources.as_deref().is_none_or(<[_]>::is_empty)
        && !config.allow_message_schedules
        && !config.allow_message_counter
}
