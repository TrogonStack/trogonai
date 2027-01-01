use chrono::{DateTime, Utc};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_base_proto::convert::timestamp_from_datetime;
use trogonai_files_proto::imports::v1alpha1;

use super::domain::{AttemptNumber, ClaimCheck, FileImportId};
use super::state::{AttemptStatus, FileImportState};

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
    file_import_id: FileImportId,
    attempt: AttemptNumber,
    claim_check: ClaimCheck,
    size: u64,
    media_type: Option<String>,
    stored_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("storage ref '{storage_ref}' does not lie under attempt {attempt} of file import '{file_import_id}'")]
pub struct ForeignStorageRefError {
    pub file_import_id: FileImportId,
    pub attempt: AttemptNumber,
    pub storage_ref: String,
}

impl ForeignStorageRefError {
    pub const REASON_CODE: &'static str = "FOREIGN_STORAGE_REF";
}

impl RecordFileStored {
    pub fn new(
        file_import_id: FileImportId,
        attempt: AttemptNumber,
        claim_check: ClaimCheck,
        size: u64,
        media_type: Option<String>,
        stored_at: DateTime<Utc>,
    ) -> Result<Self, ForeignStorageRefError> {
        if !claim_check.storage_ref().names_attempt(&file_import_id, attempt) {
            return Err(ForeignStorageRefError {
                file_import_id,
                attempt,
                storage_ref: claim_check.storage_ref().as_str().to_owned(),
            });
        }
        Ok(Self {
            file_import_id,
            attempt,
            claim_check,
            size,
            media_type,
            stored_at,
        })
    }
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
    #[error("stored size {size} exceeds the import cap of {max_bytes} bytes")]
    TooLarge { size: u64, max_bytes: u64 },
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
            Self::TooLarge { .. } => "STORED_SIZE_OVER_CAP",
        }
    }
}

impl Decider for RecordFileStored {
    type StreamId = FileImportId;
    type State = FileImportState;
    type Event = v1alpha1::FileImportEvent;
    type DecideError = RecordFileStoredError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.file_import_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let Some(attempt) = state.attempt(command.attempt) else {
            return Err(RecordFileStoredError::UnknownAttempt {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
            });
        };
        match attempt.status {
            AttemptStatus::Unstarted | AttemptStatus::Started { .. } => {
                let max_bytes = attempt.max_bytes;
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
                    .is_some_and(|recorded| recorded == &command.claim_check.to_proto()) =>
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
