use async_nats::jetstream::{kv, stream};

use super::ChannelVaultError;

/// A missing claim check can terminate delivery. Never accept a bucket that
/// can silently evict a live message, import another bucket or redirect writes.
pub(super) fn validate(required: &kv::Config, actual: &stream::Config) -> Result<(), ChannelVaultError> {
    if actual.name != format!("KV_{}", required.bucket)
        || actual.subjects != [format!("$KV.{}.>", required.bucket)]
        || actual.mirror.is_some()
        || actual.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || actual.republish.is_some()
        || actual.subject_transform.is_some()
        || actual.allow_message_schedules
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
        || !actual.deny_delete
        || actual.sealed
        || actual.no_ack
    {
        return Err(ChannelVaultError::Profile);
    }
    Ok(())
}
