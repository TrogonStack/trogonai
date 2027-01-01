use trogon_decider::{Active, Decider, Decision, WritePrecondition};

use super::domain::{Lifecycle, ScheduleId, ScheduleResumed};
use super::{ResumeSchedule, ScheduleEvent};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResumeScheduleError {
    #[error("schedule '{id}' does not exist")]
    ScheduleNotFound { id: ScheduleId },
    #[error("schedule '{id}' is already active")]
    AlreadyActive { id: ScheduleId },
    #[error("schedule '{id}' has already completed its recurrence")]
    AlreadyCompleted { id: ScheduleId },
}

impl Decider for ResumeSchedule {
    type StreamId = ScheduleId;
    type State = super::state::ScheduleState;
    type Event = ScheduleEvent;
    type DecideError = ResumeScheduleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.lifecycle() == Lifecycle::Missing {
            return Err(ResumeScheduleError::ScheduleNotFound { id: command.id.clone() });
        }
        if state.lifecycle() == Lifecycle::PresentEnabled {
            return Err(ResumeScheduleError::AlreadyActive { id: command.id.clone() });
        }
        if state.is_completed() {
            return Err(ResumeScheduleError::AlreadyCompleted { id: command.id.clone() });
        }

        Ok(Decision::event(ScheduleEvent::from(ScheduleResumed {
            id: command.id.clone(),
        })))
    }
}

#[cfg(test)]
mod tests;
