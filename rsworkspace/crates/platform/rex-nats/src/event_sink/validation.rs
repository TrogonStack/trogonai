//! Operator-provisioned stream contract.
//!
//! The adapter never creates or reconfigures `REX_EVENTS`. It reads the live
//! configuration and refuses to publish when the stream is missing or does
//! not match the contract. This keeps stream ownership with the operator.

use std::fmt::Debug;
use std::time::Duration;

use async_nats::jetstream::stream::{Config, DiscardPolicy, RetentionPolicy, StorageType};
use trogon_nats::jetstream::{JetStreamGetStream, JetStreamGetStreamInfo, is_get_stream_not_found};

use crate::constants::{EVENT_STREAM_FILTER, EVENT_STREAM_NAME};

pub const STREAM_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const STREAM_MAX_BYTES: i64 = 10 * 1024 * 1024 * 1024;
pub const STREAM_MAX_MSG_SIZE: i32 = 1024 * 1024;
pub const STREAM_DUPLICATE_WINDOW: Duration = Duration::from_secs(2 * 60);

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
    expect_eq("retention", RetentionPolicy::Limits, config.retention)?;
    expect_eq("storage", StorageType::File, config.storage)?;
    expect_eq("max_age", STREAM_MAX_AGE, config.max_age)?;
    expect_eq("max_bytes", STREAM_MAX_BYTES, config.max_bytes)?;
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
