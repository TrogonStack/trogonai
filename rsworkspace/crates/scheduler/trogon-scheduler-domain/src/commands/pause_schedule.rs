use trogon_decider::{Decider, Decision, SnapshotCadence, WritePrecondition};

use super::domain::{Lifecycle, ScheduleId, SchedulePaused};
use super::{PauseSchedule, ScheduleEvent};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PauseScheduleError {
    #[error("schedule '{id}' does not exist")]
    ScheduleNotFound { id: ScheduleId },
    #[error("schedule '{id}' was deleted")]
    ScheduleDeleted { id: ScheduleId },
    #[error("schedule '{id}' is already paused")]
    AlreadyPaused { id: ScheduleId },
    #[error("state value is missing")]
    MissingStateValue,
    #[error("unknown state value: {value}")]
    UnknownStateValue { value: i32 },
}

super::state::impl_lifecycle_error!(PauseScheduleError);

impl Decider for PauseSchedule {
    type StreamId = ScheduleId;
    type State = super::state::ScheduleState;
    type Event = ScheduleEvent;
    type DecideError = PauseScheduleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match state.lifecycle()? {
            Lifecycle::Missing => Err(PauseScheduleError::ScheduleNotFound { id: command.id.clone() }),
            Lifecycle::Deleted => Err(PauseScheduleError::ScheduleDeleted { id: command.id.clone() }),
            Lifecycle::PresentDisabled => Err(PauseScheduleError::AlreadyPaused { id: command.id.clone() }),
            Lifecycle::PresentEnabled => Ok(Decision::event(ScheduleEvent::from(SchedulePaused {
                id: command.id.clone(),
            }))),
        }
    }
}

#[cfg(test)]
mod tests;
