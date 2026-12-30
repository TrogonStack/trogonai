use chrono::{DateTime, Utc};
use trogon_decider::{Active, Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::files::imports::v1alpha1;

use super::domain::{AbandonmentCause, AttemptNumber, FetchFailureReason, FileImportId};
use super::state::{AttemptStatus, FileImportState, StateInvariantError, attempt_status};

/// Closes an open attempt that recorded no result, as `ATTEMPT_ABANDONED`. The
/// sweeper sends it with its own clock reading; the decider checks that reading
/// against the recorded deadline, so an attempt a worker can still finish is
/// never abandoned. The sweeper only touches closed attempts' objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbandonFileImportAttempt {
    pub file_import_id: FileImportId,
    pub attempt: AttemptNumber,
    pub observed_at: DateTime<Utc>,
    pub cause: AbandonmentCause,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AbandonFileImportAttemptError {
    /// The attempt was already abandoned. Success with no events.
    #[error("attempt {attempt} of file import '{file_import_id}' was already abandoned")]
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
    #[error("attempt {attempt} of file import '{file_import_id}' has not passed its deadline")]
    DeadlineNotPassed {
        file_import_id: FileImportId,
        attempt: AttemptNumber,
    },
    #[error("attempt {attempt} of file import '{file_import_id}' was never started")]
    NotStarted {
        file_import_id: FileImportId,
        attempt: AttemptNumber,
    },
    #[error("attempt {attempt} of file import '{file_import_id}' was started, so only its deadline can close it")]
    AlreadyStarted {
        file_import_id: FileImportId,
        attempt: AttemptNumber,
    },
    #[error(transparent)]
    CorruptState(#[from] StateInvariantError),
}

impl AbandonFileImportAttemptError {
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
            Self::DeadlineNotPassed { .. } => "DEADLINE_NOT_PASSED",
            Self::NotStarted { .. } => "ATTEMPT_NOT_STARTED",
            Self::AlreadyStarted { .. } => "ATTEMPT_ALREADY_STARTED",
            Self::CorruptState(_) => "FILE_IMPORT_STATE_CORRUPT",
        }
    }
}

impl Decider for AbandonFileImportAttempt {
    type StreamId = FileImportId;
    type State = FileImportState;
    type Event = v1alpha1::FileImportEvent;
    type DecideError = AbandonFileImportAttemptError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.file_import_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.check_invariants()?;
        let Some(attempt) = state.attempt(command.attempt) else {
            return Err(AbandonFileImportAttemptError::UnknownAttempt {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
            });
        };
        match attempt_status(attempt)? {
            AttemptStatus::Failed(failed)
                if FetchFailureReason::try_from(&failed.reason) == Ok(FetchFailureReason::AttemptAbandoned) =>
            {
                return Err(AbandonFileImportAttemptError::NoChange {
                    file_import_id: command.file_import_id.clone(),
                    attempt: command.attempt,
                });
            }
            AttemptStatus::Stored(_) | AttemptStatus::Failed(_) => {
                return Err(AbandonFileImportAttemptError::AttemptClosed {
                    file_import_id: command.file_import_id.clone(),
                    attempt: command.attempt,
                });
            }
            AttemptStatus::Unstarted => {
                if command.cause == AbandonmentCause::DeadlinePassed {
                    return Err(AbandonFileImportAttemptError::NotStarted {
                        file_import_id: command.file_import_id.clone(),
                        attempt: command.attempt,
                    });
                }
            }
            AttemptStatus::Started { deadline } => match command.cause {
                AbandonmentCause::DeadlinePassed if command.observed_at <= deadline => {
                    return Err(AbandonFileImportAttemptError::DeadlineNotPassed {
                        file_import_id: command.file_import_id.clone(),
                        attempt: command.attempt,
                    });
                }
                AbandonmentCause::DeadlinePassed => {}
                AbandonmentCause::DeliveriesExhausted => {
                    return Err(AbandonFileImportAttemptError::AlreadyStarted {
                        file_import_id: command.file_import_id.clone(),
                        attempt: command.attempt,
                    });
                }
            },
        }
        let reason = FetchFailureReason::AttemptAbandoned;
        Ok(Decision::event(v1alpha1::FileImportEvent {
            event: v1alpha1::FileFetchFailed {
                file_import_id: command.file_import_id.to_proto().into(),
                attempt: command.attempt.get(),
                reason: reason.to_proto(),
                retryable: reason.retryable_by_default(),
                detail: None,
                observed_at: timestamp_from_datetime(&command.observed_at).into(),
                abandonment_cause: Some(command.cause.to_proto()),
            }
            .into(),
        }))
    }
}

#[cfg(test)]
mod tests;
