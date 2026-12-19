//! Operator-provisioned stream contract.
//!
//! The adapter never creates or reconfigures `REX_EVENTS`. It reads the live
//! configuration and refuses to publish when the stream is missing or does
//! not match the contract. This keeps stream ownership with the operator.

use std::fmt::Debug;

use async_nats::jetstream::stream::{Config, DiscardPolicy, RetentionPolicy, StorageType};
use trogon_nats::jetstream::{JetStreamGetStream, JetStreamGetStreamInfo, is_get_stream_not_found};

use crate::constants::{
    EVENT_STREAM_FILTER, EVENT_STREAM_NAME, STREAM_DUPLICATE_WINDOW, STREAM_MAX_AGE, STREAM_MAX_BYTES,
    STREAM_MAX_MSG_SIZE,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StreamValidationError {
    #[error("JetStream stream {0} does not exist")]
    Missing(String),
    #[error("could not inspect JetStream stream {stream}: {reason}")]
    Inspect { stream: String, reason: String },
    #[error("JetStream stream {stream} has {field}={actual}, expected {expected}")]
    Mismatch {
        stream: String,
        field: &'static str,
        expected: String,
        actual: String,
    },
}

fn mismatch(field: &'static str, expected: impl ToString, actual: impl ToString) -> StreamValidationError {
    StreamValidationError::Mismatch {
        stream: EVENT_STREAM_NAME.to_owned(),
        field,
        expected: expected.to_string(),
        actual: actual.to_string(),
    }
}

fn expect_eq<T: PartialEq + Debug>(field: &'static str, expected: T, actual: T) -> Result<(), StreamValidationError> {
    if actual == expected {
        Ok(())
    } else {
        Err(mismatch(field, format!("{expected:?}"), format!("{actual:?}")))
    }
}

/// The production stream shape. A single-node development server can use
/// `num_replicas = 1`; validation accepts any replica count from 1 through 3.
pub fn expected_stream_config() -> Config {
    Config {
        name: EVENT_STREAM_NAME.to_owned(),
        subjects: vec![EVENT_STREAM_FILTER.to_owned()],
        retention: RetentionPolicy::Limits,
        storage: StorageType::File,
        num_replicas: 3,
        max_age: STREAM_MAX_AGE,
        max_bytes: STREAM_MAX_BYTES,
        max_message_size: STREAM_MAX_MSG_SIZE,
        discard: DiscardPolicy::Old,
        duplicate_window: STREAM_DUPLICATE_WINDOW,
        allow_rollup: false,
        ..Config::default()
    }
}

pub async fn validate_event_stream<J>(js: &J) -> Result<(), StreamValidationError>
where
    J: JetStreamGetStream<Error = async_nats::jetstream::context::GetStreamError>,
    J::Stream: JetStreamGetStreamInfo,
{
    let stream = js.get_stream(EVENT_STREAM_NAME).await.map_err(|source| {
        if is_get_stream_not_found(&source) {
            StreamValidationError::Missing(EVENT_STREAM_NAME.to_owned())
        } else {
            StreamValidationError::Inspect {
                stream: EVENT_STREAM_NAME.to_owned(),
                reason: source.to_string(),
            }
        }
    })?;
    let info = stream
        .get_info()
        .await
        .map_err(|source| StreamValidationError::Inspect {
            stream: EVENT_STREAM_NAME.to_owned(),
            reason: source.to_string(),
        })?;
    let config = info.config;
    expect_eq("subjects", vec![EVENT_STREAM_FILTER.to_owned()], config.subjects)?;
    expect_eq("subject_transform", None, config.subject_transform)?;
    expect_eq("retention", RetentionPolicy::Limits, config.retention)?;
    expect_eq("storage", StorageType::File, config.storage)?;
    expect_eq("max_age", STREAM_MAX_AGE, config.max_age)?;
    expect_eq("max_bytes", STREAM_MAX_BYTES, config.max_bytes)?;
    for (field, limit) in [
        ("max_msgs", config.max_messages),
        ("max_msgs_per_subject", config.max_messages_per_subject),
    ] {
        if limit > 0 {
            return Err(mismatch(field, "unlimited", limit));
        }
    }
    expect_eq("no_ack", false, config.no_ack)?;
    expect_eq("max_msg_size", STREAM_MAX_MSG_SIZE, config.max_message_size)?;
    expect_eq("discard", DiscardPolicy::Old, config.discard)?;
    expect_eq("duplicate_window", STREAM_DUPLICATE_WINDOW, config.duplicate_window)?;
    expect_eq("allow_rollup", false, config.allow_rollup)?;
    if !(1..=3).contains(&config.num_replicas) {
        return Err(mismatch("num_replicas", "1..=3", config.num_replicas));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
