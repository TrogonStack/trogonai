use trogon_decider::{Active, Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::scheduler::schedules::{state_v1, v1};

use super::domain::ScheduleId;

#[derive(Debug, Clone)]
pub struct RemoveSchedule {
    pub id: ScheduleId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemoveScheduleError {
    #[error("schedule '{id}' does not exist")]
    ScheduleNotFound { id: ScheduleId },
    #[error("state value is missing")]
    MissingStateValue,
    #[error("unknown state value: {value}")]
    UnknownStateValue { value: i32 },
}

impl RemoveSchedule {
    pub fn new(id: ScheduleId) -> Self {
        Self { id }
    }
}

impl Decider for RemoveSchedule {
    type StreamId = ScheduleId;
    type State = super::state::ScheduleState;
    type Event = v1::ScheduleEvent;
    type DecideError = RemoveScheduleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let Some(value) = state.state.as_ref() else {
            return Err(RemoveScheduleError::MissingStateValue);
        };
        match value.as_known() {
            Some(state_v1::StateValue::STATE_VALUE_MISSING) => {
                Err(RemoveScheduleError::ScheduleNotFound { id: command.id.clone() })
            }
            Some(
                state_v1::StateValue::STATE_VALUE_PRESENT_ENABLED | state_v1::StateValue::STATE_VALUE_PRESENT_DISABLED,
            ) => Ok(Decision::event(v1::ScheduleEvent {
                event: Some(
                    v1::ScheduleRemoved {
                        schedule_id: command.id.to_string(),
                    }
                    .into(),
                ),
            })),
            _ => Err(RemoveScheduleError::UnknownStateValue { value: value.to_i32() }),
        }
    }
}

#[cfg(test)]
mod tests;
