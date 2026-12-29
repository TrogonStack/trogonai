use trogon_decider::{Decider, Decision, SnapshotCadence, WritePrecondition};

use super::domain::{Lifecycle, ScheduleId, ScheduleResumed};
use super::{ResumeSchedule, ScheduleEvent};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResumeScheduleError {
    #[error("schedule '{id}' does not exist")]
    ScheduleNotFound { id: ScheduleId },
    #[error("schedule '{id}' was deleted")]
    ScheduleDeleted { id: ScheduleId },
    #[error("schedule '{id}' is already active")]
    AlreadyActive { id: ScheduleId },
    #[error("schedule '{id}' has already completed its recurrence")]
    AlreadyCompleted { id: ScheduleId },
    #[error("state value is missing")]
    MissingStateValue,
    #[error("unknown state value: {value}")]
    UnknownStateValue { value: i32 },
}

super::state::impl_lifecycle_error!(ResumeScheduleError);

impl Decider for ResumeSchedule {
    type StreamId = ScheduleId;
    type State = super::state::ScheduleState;
    type Event = ScheduleEvent;
    type DecideError = ResumeScheduleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match state.lifecycle()? {
            Lifecycle::Missing => Err(ResumeScheduleError::ScheduleNotFound { id: command.id.clone() }),
            Lifecycle::Deleted => Err(ResumeScheduleError::ScheduleDeleted { id: command.id.clone() }),
            Lifecycle::PresentEnabled => Err(ResumeScheduleError::AlreadyActive { id: command.id.clone() }),
            Lifecycle::PresentDisabled if state.is_completed() => {
                Err(ResumeScheduleError::AlreadyCompleted { id: command.id.clone() })
            }
            Lifecycle::PresentDisabled => Ok(Decision::event(ScheduleEvent::from(ScheduleResumed {
                id: command.id.clone(),
            }))),
        }
    }
}

#[cfg(test)]
mod tests;
