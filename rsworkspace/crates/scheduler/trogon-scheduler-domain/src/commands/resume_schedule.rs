use trogon_decider::{Active, Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::scheduler::schedules::{state_v1, v1};

use super::domain::ScheduleId;

#[derive(Debug, Clone)]
pub struct ResumeSchedule {
    pub id: ScheduleId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResumeScheduleError {
    #[error("schedule '{id}' does not exist")]
    ScheduleNotFound { id: ScheduleId },
    #[error("schedule '{id}' is already active")]
    AlreadyActive { id: ScheduleId },
    #[error("schedule '{id}' has already completed its recurrence")]
    AlreadyCompleted { id: ScheduleId },
    #[error("state value is missing")]
    MissingStateValue,
    #[error("unknown state value: {value}")]
    UnknownStateValue { value: i32 },
}

impl ResumeSchedule {
    pub fn new(id: ScheduleId) -> Self {
        Self { id }
    }
}

impl Decider for ResumeSchedule {
    type StreamId = ScheduleId;
    type State = super::state::ScheduleState;
    type Event = v1::ScheduleEvent;
    type DecideError = ResumeScheduleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let Some(value) = state.state.as_ref() else {
            return Err(ResumeScheduleError::MissingStateValue);
        };
        match value.as_known() {
            Some(state_v1::StateValue::STATE_VALUE_MISSING) => {
                Err(ResumeScheduleError::ScheduleNotFound { id: command.id.clone() })
            }
            Some(state_v1::StateValue::STATE_VALUE_PRESENT_ENABLED) => {
                Err(ResumeScheduleError::AlreadyActive { id: command.id.clone() })
            }
            Some(state_v1::StateValue::STATE_VALUE_PRESENT_DISABLED) => {
                if state.completed == Some(true) {
                    return Err(ResumeScheduleError::AlreadyCompleted { id: command.id.clone() });
                }
                Ok(Decision::event(v1::ScheduleEvent {
                    event: Some(
                        v1::ScheduleResumed {
                            schedule_id: command.id.to_string(),
                        }
                        .into(),
                    ),
                }))
            }
            _ => Err(ResumeScheduleError::UnknownStateValue { value: value.to_i32() }),
        }
    }
}

#[cfg(test)]
mod tests;
