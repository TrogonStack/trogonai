use chrono::{DateTime, Utc};
use trogon_decider::{Active, Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::files::imports::v1alpha1;

use super::domain::{AttemptNumber, DeliveryBudget, DeliveryBudgetError, FileImportId};
use super::state::{AttemptStatus, FileImportState, StateInvariantError, attempt_status};

/// Starts the open attempt's deadline when a worker takes a fetch slot. The
/// deadline is `started_at` plus the worker consumer's whole delivery budget,
/// so the sweeper never abandons an attempt a redelivery could still finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartFileImportAttempt {
    pub file_import_id: FileImportId,
    pub attempt: AttemptNumber,
    pub started_at: DateTime<Utc>,
    pub delivery_budget: DeliveryBudget,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StartFileImportAttemptError {
    /// A redelivery already started this attempt. Success with no events.
    #[error("attempt {attempt} of file import '{file_import_id}' already started")]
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
    Deadline(#[from] DeliveryBudgetError),
    #[error(transparent)]
    CorruptState(#[from] StateInvariantError),
}

impl StartFileImportAttemptError {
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
            Self::Deadline(_) => "ATTEMPT_DEADLINE_OUT_OF_RANGE",
            Self::CorruptState(_) => "FILE_IMPORT_STATE_CORRUPT",
        }
    }
}

impl Decider for StartFileImportAttempt {
    type StreamId = FileImportId;
    type State = FileImportState;
    type Event = v1alpha1::FileImportEvent;
    type DecideError = StartFileImportAttemptError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.file_import_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.check_invariants()?;
        let Some(attempt) = state.attempt(command.attempt) else {
            return Err(StartFileImportAttemptError::UnknownAttempt {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
            });
        };
        match attempt_status(attempt)? {
            AttemptStatus::Started { .. } => Err(StartFileImportAttemptError::NoChange {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
            }),
            AttemptStatus::Stored(_) | AttemptStatus::Failed(_) => Err(StartFileImportAttemptError::AttemptClosed {
                file_import_id: command.file_import_id.clone(),
                attempt: command.attempt,
            }),
            AttemptStatus::Unstarted => {
                let deadline = command.delivery_budget.deadline_from(command.started_at)?;
                Ok(Decision::event(v1alpha1::FileImportEvent {
                    event: v1alpha1::FileImportAttemptStarted {
                        file_import_id: command.file_import_id.to_proto().into(),
                        attempt: command.attempt.get(),
                        started_at: timestamp_from_datetime(&command.started_at).into(),
                        attempt_deadline: timestamp_from_datetime(&deadline).into(),
                    }
                    .into(),
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests;
