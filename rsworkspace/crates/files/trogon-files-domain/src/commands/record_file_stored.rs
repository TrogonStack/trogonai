use chrono::{DateTime, Utc};
use trogon_decider::{Active, Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::files::imports::v1alpha1;

use super::domain::{AttemptNumber, ClaimCheck, FileImportId};
use super::state::{AttemptStatus, FileImportState, StateInvariantError, attempt_status};

/// Records the stored object of an attempt. The object must lie under
/// `imports/{file_import_id}/{attempt}/`, so a stored object always names the
/// attempt that wrote it and the sweeper can tell orphans apart.
///
/// Worker contract: a worker never sends this for more than the import's
/// `max_bytes`. A download that grows past the cap closes the attempt with
/// `RecordFileFetchFailure(TOO_LARGE)` instead. The `TooLarge` refusal below is
/// only a guard against a worker that breaks this contract; a refusal leaves
/// the attempt open until the sweeper abandons it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordFileStored {
    pub file_import_id: FileImportId,
    pub attempt: AttemptNumber,
    pub claim_check: ClaimCheck,
    pub size: u64,
    pub media_type: Option<String>,
    pub stored_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecordFileStoredError {
    /// A redelivery recorded this same object already. Success with no events.
    #[error("attempt {attempt} of file import '{file_import_id}' already stored this object")]
    NoChange {
        file_import_id: FileImportId,
        attempt: AttemptNumber,
    },
    #[error("file import '{file_import_id}' has no attempt {attempt}")]
    UnknownAttempt {
        file_import_id: FileImportId,
        attempt: AttemptNumber,
    },
    #[error("attempt {attempt} of file import '{file_import_id}' is closed")]
    AttemptClosed {
        file_import_id: FileImportId,
        attempt: AttemptNumber,
    },
    #[error("storage ref '{storage_ref}' does not lie under attempt {attempt} of file import '{file_import_id}'")]
    ForeignStorageRef {
        file_import_id: FileImportId,
        attempt: AttemptNumber,
        storage_ref: String,
    },
    #[error("stored size {size} exceeds the import cap of {max_bytes} bytes")]
    TooLarge { size: u64, max_bytes: u64 },
    #[error(transparent)]
    CorruptState(#[from] StateInvariantError),
}

impl RecordFileStoredError {
    /// Whether the command succeeded without appending events.
    pub fn is_no_change(&self) -> bool {
        matches!(self, Self::NoChange { .. })
    }

    /// Stable reason code within [`crate::constants::FILES_ERROR_DOMAIN`].
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NoChange { .. } => "NO_CHANGE",
            Self::UnknownAttempt { .. } => "UNKNOWN_ATTEMPT",
            Self::AttemptClosed { .. } => "ATTEMPT_CLOSED",
            Self::ForeignStorageRef { .. } => "FOREIGN_STORAGE_REF",
            Self::TooLarge { .. } => "STORED_SIZE_OVER_CAP",
            Self::CorruptState(_) => "FILE_IMPORT_STATE_CORRUPT",
        }
    }
}

impl Decider for RecordFileStored {
    type StreamId = FileImportId;
    type State = FileImportState;
    type Event = v1alpha1::FileImportEvent;
    type DecideError = RecordFileStoredError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.file_import_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.check_invariants()?;
        if !command
            .claim_check
            .storage_ref()
            .names_attempt(&command.file_import_id, command.attempt)
        {
            return Err(RecordFileStoredError::ForeignStorageRef {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
                storage_ref: command.claim_check.storage_ref().as_str().to_owned(),
            });
        }
        let Some(attempt) = state.attempt(command.attempt) else {
            return Err(RecordFileStoredError::UnknownAttempt {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
            });
        };
        match attempt_status(attempt)? {
            AttemptStatus::Unstarted | AttemptStatus::Started { .. } => {
                let max_bytes = state.max_bytes()?;
                if command.size > max_bytes {
                    return Err(RecordFileStoredError::TooLarge {
                        size: command.size,
                        max_bytes,
                    });
                }
                Ok(Decision::event(v1alpha1::FileImportEvent {
                    event: v1alpha1::FileStored {
                        file_import_id: command.file_import_id.to_proto().into(),
                        attempt: command.attempt.get(),
                        claim_check: command.claim_check.to_proto().into(),
                        size: command.size,
                        media_type: command.media_type.clone(),
                        stored_at: timestamp_from_datetime(&command.stored_at).into(),
                    }
                    .into(),
                }))
            }
            AttemptStatus::Stored(stored)
                if stored
                    .claim_check
                    .as_option()
                    .is_some_and(|recorded| ClaimCheck::try_from(recorded).as_ref() == Ok(&command.claim_check)) =>
            {
                Err(RecordFileStoredError::NoChange {
                    file_import_id: command.file_import_id.clone(),
                    attempt: command.attempt,
                })
            }
            AttemptStatus::Stored(_) | AttemptStatus::Failed(_) => Err(RecordFileStoredError::AttemptClosed {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
            }),
        }
    }
}

#[cfg(test)]
mod tests;
