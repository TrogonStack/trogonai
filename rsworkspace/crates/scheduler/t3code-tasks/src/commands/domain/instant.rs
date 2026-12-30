use buffa_types::google::protobuf::Timestamp;
use chrono::{DateTime, Utc};

use crate::constants::{MAX_TIMESTAMP_SECONDS, MIN_TIMESTAMP_SECONDS};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InstantError {
    #[error("timestamp is missing")]
    Missing,
    #[error("timestamp is outside years 0001 to 9999")]
    OutOfRange,
}

/// A moment named by a caller. The deciders have no clock of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instant(DateTime<Utc>);

impl Instant {
    pub fn new(seconds: i64, nanos: i32) -> Result<Self, InstantError> {
        if !(MIN_TIMESTAMP_SECONDS..=MAX_TIMESTAMP_SECONDS).contains(&seconds) {
            return Err(InstantError::OutOfRange);
        }
        // Chrono also takes leap-second nanos, which a protobuf `Timestamp` cannot hold.
        let nanos = u32::try_from(nanos)
            .ok()
            .filter(|nanos| *nanos < 1_000_000_000)
            .ok_or(InstantError::OutOfRange)?;
        DateTime::from_timestamp(seconds, nanos)
            .map(Self)
            .ok_or(InstantError::OutOfRange)
    }

    pub fn from_proto(value: Option<&Timestamp>) -> Result<Self, InstantError> {
        let value = value.ok_or(InstantError::Missing)?;
        Self::new(value.seconds, value.nanos)
    }

    pub fn to_proto(self) -> Timestamp {
        Timestamp {
            seconds: self.0.timestamp(),
            nanos: self.0.timestamp_subsec_nanos().cast_signed(),
            ..Default::default()
        }
    }
}
