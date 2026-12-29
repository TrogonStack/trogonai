use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::convert::DurationConversionError;

use super::domain::{Lifecycle, ScheduleCreated, ScheduleId};
use super::{CreateSchedule, ScheduleEvent};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CreateScheduleDecideError {
    #[error("schedule '{id}' already exists")]
    AlreadyExists { id: ScheduleId },
    #[error("schedule '{id}' was deleted")]
    ScheduleDeleted { id: ScheduleId },
    #[error("schedule duration is invalid: {source}")]
    DurationConversion {
        #[from]
        source: DurationConversionError,
    },
    #[error("state value is missing")]
    MissingStateValue,
    #[error("unknown state value: {value}")]
    UnknownStateValue { value: i32 },
}

super::state::impl_lifecycle_error!(CreateScheduleDecideError);

impl Decider for CreateSchedule {
    type StreamId = ScheduleId;
    type State = super::state::ScheduleState;
    type Event = ScheduleEvent;
    type DecideError = CreateScheduleDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match state.lifecycle()? {
            Lifecycle::Missing => Ok(Decision::event(ScheduleEvent::try_from(ScheduleCreated {
                id: &command.id,
                status: command.status,
                schedule: &command.schedule,
                catchup_window: command.catchup_window.as_ref(),
                delivery: &command.delivery,
                message: &command.message,
            })?)),
            Lifecycle::PresentEnabled | Lifecycle::PresentDisabled => {
                Err(CreateScheduleDecideError::AlreadyExists { id: command.id.clone() })
            }
            Lifecycle::Deleted => Err(CreateScheduleDecideError::ScheduleDeleted { id: command.id.clone() }),
        }
    }
}

#[cfg(test)]
mod tests;
