use std::num::NonZeroUsize;
use std::time::Duration;

use async_nats::jetstream::context::{CreateStreamError, GetStreamError};
use async_nats::jetstream::stream::{
    Config as StreamConfig, DiscardPolicy, PersistenceMode, RetentionPolicy, StorageType,
};
use async_nats::jetstream::{self, stream::Stream};
use trogon_decider_nats::{ProtectedHistoryError, require_protected_history};
use trogon_nats::jetstream::{is_create_stream_already_exists, is_get_stream_not_found};

/// The connection audit stream. One stream holds the sensitive facts; the
/// Connection is the subject key.
pub const CONNECTION_AUDIT_STREAM_NAME: &str = "CONNECTION_AUDIT";
pub const CONNECTION_AUDIT_SUBJECT_PREFIX: &str = "connection-audit";
/// Lost acknowledgements are retried inside this window.
pub const CONNECTION_AUDIT_DUPLICATE_WINDOW: Duration = Duration::from_secs(120);

/// Protected stream shape for authoritative connection audit facts.
pub fn connection_audit_stream_config(replicas: NonZeroUsize) -> StreamConfig {
    StreamConfig {
        name: CONNECTION_AUDIT_STREAM_NAME.to_owned(),
        subjects: vec![format!("{CONNECTION_AUDIT_SUBJECT_PREFIX}.>")],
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
        duplicate_window: CONNECTION_AUDIT_DUPLICATE_WINDOW,
        num_replicas: replicas.get(),
        ..Default::default()
    }
}

/// Opens an existing stream and refuses any configuration that could lose or
/// rewrite acknowledged facts.
pub async fn open_connection_audit_stream(
    js: &jetstream::Context,
    stream_name: &str,
) -> Result<Stream, ConnectionAuditStreamError> {
    let stream = js
        .get_stream(stream_name)
        .await
        .map_err(|source| ConnectionAuditStreamError::Get {
            stream: stream_name.to_owned(),
            source,
        })?;
    validate_connection_audit_stream(&stream.cached_info().config)?;
    Ok(stream)
}

pub fn validate_connection_audit_stream(config: &StreamConfig) -> Result<(), ConnectionAuditStreamError> {
    require_protected_history(config)?;
    let required_subject = format!("{CONNECTION_AUDIT_SUBJECT_PREFIX}.>");
    if !config.subjects.contains(&required_subject) {
        return Err(ConnectionAuditStreamError::MissingSubject(required_subject));
    }
    if config.duplicate_window < CONNECTION_AUDIT_DUPLICATE_WINDOW {
        return Err(ConnectionAuditStreamError::DuplicateWindow);
    }
    Ok(())
}

/// Creates the protected stream, or validates an existing one. This is an
/// operator/test helper; the writer itself only opens an existing stream.
pub async fn provision_connection_audit_stream(
    js: &jetstream::Context,
    replicas: NonZeroUsize,
) -> Result<Stream, ConnectionAuditStreamError> {
    let config = connection_audit_stream_config(replicas);
    match js.get_stream(CONNECTION_AUDIT_STREAM_NAME).await {
        Ok(existing) => {
            validate_connection_audit_stream(&existing.cached_info().config)?;
            return Ok(existing);
        }
        Err(source) if is_get_stream_not_found(&source) => {}
        Err(source) => {
            return Err(ConnectionAuditStreamError::Get {
                stream: CONNECTION_AUDIT_STREAM_NAME.to_owned(),
                source,
            });
        }
    }
    match js.create_stream(config).await {
        Ok(stream) => {
            validate_connection_audit_stream(&stream.cached_info().config)?;
            Ok(stream)
        }
        Err(source) if is_create_stream_already_exists(&source) => {
            let stream = js.get_stream(CONNECTION_AUDIT_STREAM_NAME).await.map_err(|source| {
                ConnectionAuditStreamError::Get {
                    stream: CONNECTION_AUDIT_STREAM_NAME.to_owned(),
                    source,
                }
            })?;
            validate_connection_audit_stream(&stream.cached_info().config)?;
            Ok(stream)
        }
        Err(source) => Err(ConnectionAuditStreamError::Create {
            stream: CONNECTION_AUDIT_STREAM_NAME.to_owned(),
            source,
        }),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionAuditStreamError {
    #[error("the connection audit stream is not protected history: {0}")]
    Unprotected(#[from] ProtectedHistoryError),
    #[error("the connection audit stream is missing subject '{0}'")]
    MissingSubject(String),
    #[error("the connection audit stream duplicate window is too short")]
    DuplicateWindow,
    #[error("failed to read connection audit stream '{stream}'")]
    Get {
        stream: String,
        #[source]
        source: GetStreamError,
    },
    #[error("failed to create connection audit stream '{stream}'")]
    Create {
        stream: String,
        #[source]
        source: CreateStreamError,
    },
}
