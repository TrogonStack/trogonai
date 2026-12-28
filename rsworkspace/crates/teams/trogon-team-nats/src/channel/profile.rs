use async_nats::jetstream::{kv, stream};
use trogon_decider_nats::require_protected_history;

use super::ChannelStoreError;
use crate::profile::isolated;

pub(crate) fn validate_history(required: &stream::Config, actual: &stream::Config) -> Result<(), ChannelStoreError> {
    require_protected_history(actual)?;
    if actual.name != required.name
        || actual.subjects != required.subjects
        || actual.max_bytes != required.max_bytes
        || actual.max_messages > 0
        || actual.discard_new_per_subject
        || !isolated(actual)
    {
        return Err(ChannelStoreError::StreamMismatch);
    }
    Ok(())
}

pub(crate) fn validate_snapshots(required: &kv::Config, actual: &stream::Config) -> Result<(), ChannelStoreError> {
    if actual.name != format!("KV_{}", required.bucket)
        || actual.subjects != [format!("$KV.{}.>", required.bucket)]
        || !isolated(actual)
        || actual.storage != required.storage
        || actual.persist_mode == Some(stream::PersistenceMode::Async)
        || actual.discard != stream::DiscardPolicy::New
        || actual.retention != stream::RetentionPolicy::Limits
        || !actual.max_age.is_zero()
        || actual.max_messages > 0
        || actual.max_messages_per_subject != required.history
        || actual.max_bytes != required.max_bytes
        || actual.max_message_size != required.max_value_size
        || actual.allow_message_ttl
        || actual.allow_message_counter
        || actual.sealed
        || actual.no_ack
    {
        return Err(ChannelStoreError::SnapshotMismatch);
    }
    Ok(())
}
