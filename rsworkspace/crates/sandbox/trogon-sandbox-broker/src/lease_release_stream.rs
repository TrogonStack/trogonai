//! The stream that keeps lease releases until a snapshot builder takes them.

use async_nats::jetstream::{self, stream};
use trogon_sandbox_protocol::subjects::{LEASE_RELEASE_STREAM, LEASE_RELEASED_FILTER};

use crate::constants::{
    LEASE_RELEASE_DUPLICATE_WINDOW, LEASE_RELEASE_MAX_MESSAGE_BYTES, LEASE_RELEASE_STREAM_MAX_AGE,
    LEASE_RELEASE_STREAM_MAX_BYTES, LEASE_RELEASE_STREAM_MAX_MESSAGES,
};
pub use crate::lease_release_stream_error::LeaseReleaseStreamError;

/// Creates the lease release stream when missing and checks that an existing one keeps releases for a single
/// consumer. The broker opens it before it announces any release, and the snapshot builder before it reads them, so
/// a release published while no builder runs waits for the next one.
pub async fn ensure_lease_release_stream(js: &jetstream::Context) -> Result<stream::Stream, LeaseReleaseStreamError> {
    let stream = js
        .get_or_create_stream(stream::Config {
            name: LEASE_RELEASE_STREAM.to_string(),
            subjects: vec![LEASE_RELEASED_FILTER.to_string()],
            retention: stream::RetentionPolicy::WorkQueue,
            discard: stream::DiscardPolicy::Old,
            max_age: LEASE_RELEASE_STREAM_MAX_AGE,
            max_messages: LEASE_RELEASE_STREAM_MAX_MESSAGES,
            max_bytes: LEASE_RELEASE_STREAM_MAX_BYTES,
            max_message_size: LEASE_RELEASE_MAX_MESSAGE_BYTES,
            duplicate_window: LEASE_RELEASE_DUPLICATE_WINDOW,
            max_consumers: 1,
            storage: stream::StorageType::File,
            num_replicas: 1,
            ..Default::default()
        })
        .await?;
    let config = &stream.cached_info().config;
    if !(config.retention == stream::RetentionPolicy::WorkQueue
        && config.storage == stream::StorageType::File
        && !config.no_ack
        && config.max_consumers == 1
        && config.subjects == [LEASE_RELEASED_FILTER])
    {
        return Err(LeaseReleaseStreamError::Policy);
    }
    Ok(stream)
}
