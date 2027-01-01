use chrono::{DateTime, Utc};

use super::{MessageError, constants::ATTACHMENT_LEASE, state_values::timestamp_seconds_supported};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PeerTimeError {
    #[error("timestamp '{field}' is outside the supported range")]
    TimestampRange { field: &'static str },
    #[error("reported activity is in the future")]
    FutureActivity,
}

fn supported(at: DateTime<Utc>) -> bool {
    timestamp_seconds_supported(at.timestamp()) && at.timestamp_subsec_nanos() < 1_000_000_000
}

pub(super) fn attachment_time(now: DateTime<Utc>, field: &'static str) -> Result<(), PeerTimeError> {
    if !supported(now) {
        return Err(PeerTimeError::TimestampRange { field });
    }
    Ok(())
}

pub(super) fn lease_deadline(now: DateTime<Utc>) -> Result<DateTime<Utc>, PeerTimeError> {
    attachment_time(now, "attachment.observed_at")?;
    now.checked_add_signed(ATTACHMENT_LEASE)
        .filter(|deadline| supported(*deadline))
        .ok_or(PeerTimeError::TimestampRange {
            field: "attachment.expires_at",
        })
}

pub(super) fn message_time(now: DateTime<Utc>, field: &'static str) -> Result<(), MessageError> {
    if !supported(now) {
        return Err(MessageError::TimestampRange { field });
    }
    Ok(())
}
