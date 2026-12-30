use trogon_decider::{Active, Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::files::imports::v1alpha1;

use super::domain::{AttemptNumber, FetchFailureReason, FileImportId, RecordableFailureReason};
use super::state::{AttemptStatus, FileImportState, StateInvariantError, attempt_status};

/// Records a terminal fetch failure for an attempt. Whether a user retry can
/// plausibly succeed follows from the reason; it never retries on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordFileFetchFailure {
    pub file_import_id: FileImportId,
    pub attempt: AttemptNumber,
    pub reason: RecordableFailureReason,
    /// Operator-facing detail. Never carries file content or credentials.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecordFileFetchFailureError {
    /// A redelivery recorded this same failure already. Success with no events.
    #[error("attempt {attempt} of file import '{file_import_id}' already failed for this reason")]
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
    #[error(transparent)]
    CorruptState(#[from] StateInvariantError),
}

impl RecordFileFetchFailureError {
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
            Self::CorruptState(_) => "FILE_IMPORT_STATE_CORRUPT",
        }
    }
}

impl Decider for RecordFileFetchFailure {
    type StreamId = FileImportId;
    type State = FileImportState;
    type Event = v1alpha1::FileImportEvent;
    type DecideError = RecordFileFetchFailureError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.file_import_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.check_invariants()?;
        let Some(attempt) = state.attempt(command.attempt) else {
            return Err(RecordFileFetchFailureError::UnknownAttempt {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
            });
        };
        let reason = command.reason.reason();
        match attempt_status(attempt)? {
            AttemptStatus::Unstarted | AttemptStatus::Started { .. } => {
                Ok(Decision::event(v1alpha1::FileImportEvent {
                    event: v1alpha1::FileFetchFailed {
                        file_import_id: command.file_import_id.to_proto().into(),
                        attempt: command.attempt.get(),
                        reason: reason.to_proto(),
                        retryable: reason.retryable_by_default(),
                        detail: command.detail.clone(),
                        observed_at: buffa::MessageField::none(),
                        abandonment_cause: None,
                    }
                    .into(),
                }))
            }
            AttemptStatus::Failed(failed) if FetchFailureReason::try_from(&failed.reason) == Ok(reason) => {
                Err(RecordFileFetchFailureError::NoChange {
                    file_import_id: command.file_import_id.clone(),
                    attempt: command.attempt,
                })
            }
            AttemptStatus::Stored(_) | AttemptStatus::Failed(_) => Err(RecordFileFetchFailureError::AttemptClosed {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
            }),
        }
    }
}

#[cfg(test)]
mod tests;
