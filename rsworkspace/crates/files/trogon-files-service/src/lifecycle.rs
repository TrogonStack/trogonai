//! What one stored `FileImport` event means for its attempt, read from the
//! `Trogon-Event-Type` header and the payload alone, so the worker and the
//! sweeper can skip events without replaying the stream.

use async_nats::HeaderMap;
use buffa::{Message, MessageName};
use chrono::{DateTime, Utc};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_files_domain::domain::{AttemptNumber, AttemptNumberError};
use trogonai_base_proto::convert::datetime_from_timestamp;
use trogonai_files_proto::imports::v1alpha1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptEvent {
    /// The event opens `attempt`: `FileImportRequested` opens attempt 1 and
    /// `FileImportRetried` the attempt it names.
    Opened(AttemptNumber),
    Started {
        attempt: AttemptNumber,
        deadline: DateTime<Utc>,
    },
    /// `FileStored` or `FileFetchFailed` closed `attempt`.
    Closed(AttemptNumber),
    /// The event does not change any attempt.
    Other,
}

#[derive(Debug, thiserror::Error)]
pub enum AttemptEventError {
    #[error("event carries no {TROGON_EVENT_TYPE} header")]
    MissingType,
    #[error("{event_type} payload does not decode: {reason}")]
    Undecodable { event_type: &'static str, reason: String },
    #[error(transparent)]
    Attempt(#[from] AttemptNumberError),
    #[error("FileImportAttemptStarted carries no readable attempt_deadline")]
    Deadline,
}

impl AttemptEvent {
    pub fn read(headers: Option<&HeaderMap>, payload: &[u8]) -> Result<Self, AttemptEventError> {
        let event_type = headers
            .and_then(|headers| headers.get(TROGON_EVENT_TYPE))
            .map(|value| value.as_str())
            .ok_or(AttemptEventError::MissingType)?;
        Self::from_parts(event_type, payload)
    }

    pub fn from_parts(event_type: &str, payload: &[u8]) -> Result<Self, AttemptEventError> {
        Ok(match event_type {
            v1alpha1::FileImportRequested::FULL_NAME => Self::Opened(AttemptNumber::FIRST),
            v1alpha1::FileImportRetried::FULL_NAME => Self::Opened(AttemptNumber::new(
                decode::<v1alpha1::FileImportRetried>(payload)?.attempt,
            )?),
            v1alpha1::FileImportAttemptStarted::FULL_NAME => {
                let started = decode::<v1alpha1::FileImportAttemptStarted>(payload)?;
                let deadline = started
                    .attempt_deadline
                    .as_option()
                    .and_then(|deadline| datetime_from_timestamp(deadline).ok())
                    .ok_or(AttemptEventError::Deadline)?;
                Self::Started {
                    attempt: AttemptNumber::new(started.attempt)?,
                    deadline,
                }
            }
            v1alpha1::FileStored::FULL_NAME => {
                Self::Closed(AttemptNumber::new(decode::<v1alpha1::FileStored>(payload)?.attempt)?)
            }
            v1alpha1::FileFetchFailed::FULL_NAME => Self::Closed(AttemptNumber::new(
                decode::<v1alpha1::FileFetchFailed>(payload)?.attempt,
            )?),
            _ => Self::Other,
        })
    }
}

fn decode<M: Message + MessageName>(payload: &[u8]) -> Result<M, AttemptEventError> {
    M::decode_from_slice(payload).map_err(|error| AttemptEventError::Undecodable {
        event_type: M::FULL_NAME,
        reason: error.to_string(),
    })
}

#[cfg(test)]
mod tests;
