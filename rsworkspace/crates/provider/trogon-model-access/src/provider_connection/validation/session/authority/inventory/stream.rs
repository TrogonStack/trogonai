//! Operator stream shape for attempt-approval history.
//!
//! Deployment builds and creates this stream. Admission never provisions it.
//! JetStream `STREAM.MSG.GET` is stream-wide, so admission requires exactly
//! one literal broker tenant filter.

use std::time::Duration;

use async_nats::jetstream::stream::{Config, DiscardPolicy, PersistenceMode, RetentionPolicy, StorageType};

use super::{APPROVAL_STREAM, TenantAccount, approval_subjects};

/// Protected history configuration for one broker tenant's approval subjects.
///
/// The returned config satisfies [`trogon_decider_nats::require_protected_history`].
/// Callers must create the stream explicitly; this helper never opens JetStream.
pub fn approval_stream_config(tenant: &TenantAccount) -> Config {
    Config {
        name: APPROVAL_STREAM.into(),
        subjects: vec![approval_subjects(tenant)],
        storage: StorageType::File,
        persist_mode: Some(PersistenceMode::Default),
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::New,
        max_age: Duration::ZERO,
        deny_delete: true,
        deny_purge: true,
        allow_rollup: false,
        allow_atomic_publish: true,
        no_ack: false,
        sealed: false,
        allow_message_ttl: false,
        allow_message_counter: false,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests;
