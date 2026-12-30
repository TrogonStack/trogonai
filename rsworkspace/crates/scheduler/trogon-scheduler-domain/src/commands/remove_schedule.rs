use trogon_decider::{Decider, Decision, SnapshotCadence, WritePrecondition};

use super::domain::{Lifecycle, LifecycleError, ScheduleId, ScheduleRemoved};
use super::{RemoveSchedule, ScheduleEvent};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemoveScheduleError {
    #[error("schedule '{id}' does not exist")]
    ScheduleNotFound { id: ScheduleId },
    #[error("schedule '{id}' was deleted")]
    ScheduleDeleted { id: ScheduleId },
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),
}

impl Decider for RemoveSchedule {
    type StreamId = ScheduleId;
    type State = super::state::ScheduleState;
    type Event = ScheduleEvent;
    type DecideError = RemoveScheduleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match state.lifecycle()? {
            Lifecycle::Missing => Err(RemoveScheduleError::ScheduleNotFound { id: command.id.clone() }),
            Lifecycle::PresentEnabled | Lifecycle::PresentDisabled => {
                Ok(Decision::event(ScheduleEvent::from(ScheduleRemoved {
                    id: command.id.clone(),
                })))
            }
            Lifecycle::Deleted => Err(RemoveScheduleError::ScheduleDeleted { id: command.id.clone() }),
        }
    }
}

#[cfg(test)]
mod tests;
