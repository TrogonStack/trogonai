use async_nats::jetstream::stream::{Config, DiscardPolicy, PersistenceMode, RetentionPolicy, StorageType};

/// Checks that a stream used as authoritative history preserves its events.
pub fn require_protected_history(config: &Config) -> Result<(), ProtectedHistoryError> {
    if config.storage != StorageType::File || config.persist_mode == Some(PersistenceMode::Async) {
        return Err(ProtectedHistoryError::Persistence);
    }
    if !config.allow_atomic_publish || config.no_ack || config.sealed {
        return Err(ProtectedHistoryError::Append);
    }
    if !config.deny_delete || !config.deny_purge || config.allow_rollup {
        return Err(ProtectedHistoryError::Removal);
    }
    if config.retention != RetentionPolicy::Limits || !config.max_age.is_zero() || config.allow_message_ttl {
        return Err(ProtectedHistoryError::Retention);
    }
    if config.max_messages_per_subject > 0
        || (config.max_messages > 0 || config.max_bytes > 0) && config.discard != DiscardPolicy::New
    {
        return Err(ProtectedHistoryError::Eviction);
    }
    if config.subject_transform.is_some() || config.allow_message_counter {
        return Err(ProtectedHistoryError::Mutation);
    }
    Ok(())
}

/// A stream setting that would weaken authoritative event history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProtectedHistoryError {
    /// Storage is volatile or acknowledges asynchronously persisted writes.
    #[error("event history requires synchronous file persistence")]
    Persistence,
    /// The stream does not accept acknowledged atomic batches.
    #[error("event history requires acknowledged atomic appends")]
    Append,
    /// A mutation can remove an existing event.
    #[error("event history must deny deletions, purges and rollups")]
    Removal,
    /// Retention can remove events without an explicit write.
    #[error("event history must retain events without expiry")]
    Retention,
    /// A capacity limit can discard existing events.
    #[error("event history capacity cannot evict previous events")]
    Eviction,
    /// Server transformations can change the stored subject or payload.
    #[error("event history cannot transform subjects or count messages")]
    Mutation,
}
