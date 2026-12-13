//! Writing a session's [`Record`] down, and reading it back.

use trogonai_harness_host::HostFailureError;
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_types::SessionId;

use super::MAX_RECORD_BYTES;
use super::naming::record_name;
use super::record::{InvalidRecordError, ParseRecordError, Record, parse_record, record_wire};

/// Why a record could not be saved.
#[derive(Debug, thiserror::Error)]
pub enum SaveRecordError {
    /// The record does not hang together on its own.
    #[error(transparent)]
    Invalid(#[from] InvalidRecordError),
    /// The record serializes to more than a store keeps.
    #[error("a terminal record grew past what a store keeps")]
    TooLarge,
    /// The capability could not put the record's bytes in place.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Why a record could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum LoadRecordError {
    /// No record is filed for that session.
    #[error("no terminal record is filed for that session")]
    NotFound,
    /// The filed record is larger than a store will read back.
    #[error("the filed terminal record is larger than a store will read back")]
    TooLarge,
    /// What was read back does not parse as a record.
    #[error(transparent)]
    Invalid(#[from] ParseRecordError),
    /// The capability could not reach the record's bytes.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Puts `record` down under its own session id, replacing whatever was there.
///
/// # Errors
///
/// Returns [`SaveRecordError::Invalid`] when `record` fails its own
/// [`Record::validate`], [`SaveRecordError::TooLarge`] when its wire form is
/// larger than a store keeps, and [`SaveRecordError::Store`] when the
/// capability cannot put the bytes in place.
pub(crate) async fn save_record(
    capability: &mut SessionChildCapability,
    record: &Record,
) -> Result<(), SaveRecordError> {
    record.validate()?;
    #[expect(clippy::expect_used, reason = "a record wire writes down")]
    let bytes = serde_json::to_vec(&record_wire(record)).expect("a record wire writes down");
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(SaveRecordError::TooLarge);
    }
    let name = ManagedName::new(record_name(&record.session_id))?;
    capability
        .atomic_replace(ManagedChildKind::TerminalState, &name, &bytes)
        .await?;
    Ok(())
}

/// Reads back what [`save_record`] last put down for `session_id`.
///
/// # Errors
///
/// Returns [`LoadRecordError::NotFound`] when no record is filed for
/// `session_id`, [`LoadRecordError::TooLarge`] when the filed bytes are
/// larger than [`MAX_RECORD_BYTES`], [`LoadRecordError::Invalid`] when what
/// was read back does not parse as a [`Record`], and
/// [`LoadRecordError::Store`] when the capability cannot reach the file.
pub(crate) async fn load_record(
    capability: &mut SessionChildCapability,
    session_id: &SessionId,
) -> Result<Record, LoadRecordError> {
    let name = ManagedName::new(record_name(session_id))?;
    let file = capability
        .open_file_read_only(ManagedChildKind::TerminalState, &name)
        .await
        .map_err(|error| match error {
            ChildStoreError::NotFound => LoadRecordError::NotFound,
            other => LoadRecordError::Store(other),
        })?;
    let bytes = file.read_to_end(MAX_RECORD_BYTES).await.map_err(|error| match error {
        ChildStoreError::Host(HostFailureError::TooLarge) => LoadRecordError::TooLarge,
        other => LoadRecordError::Store(other),
    })?;
    Ok(parse_record(&bytes)?)
}

#[cfg(test)]
mod tests;
