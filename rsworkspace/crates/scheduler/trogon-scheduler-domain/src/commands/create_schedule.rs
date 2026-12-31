use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_base_proto::convert::DurationConversionError;

use super::domain::{Lifecycle, ScheduleCreated, ScheduleId};
use super::{CreateSchedule, ScheduleEvent};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CreateScheduleDecideError {
    #[error("schedule '{id}' already exists")]
    AlreadyExists { id: ScheduleId },
    #[error("schedule duration is invalid: {source}")]
    DurationConversion {
        #[from]
        source: DurationConversionError,
    },
}

impl Decider for CreateSchedule {
    type StreamId = ScheduleId;
    type State = super::state::ScheduleState;
    type Event = ScheduleEvent;
    type DecideError = CreateScheduleDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.lifecycle() != Lifecycle::Missing {
            return Err(CreateScheduleDecideError::AlreadyExists { id: command.id.clone() });
        }

        Ok(Decision::event(ScheduleEvent::try_from(ScheduleCreated {
            id: &command.id,
            status: command.status,
            schedule: &command.schedule,
            catchup_window: command.catchup_window.as_ref(),
            delivery: &command.delivery,
            message: &command.message,
        })?))
    }
}

#[cfg(test)]
mod tests;
