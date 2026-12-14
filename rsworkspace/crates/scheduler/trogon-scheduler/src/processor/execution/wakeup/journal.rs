use trogon_decider_runtime::{AppendStreamRequest, CommandId, Event, StreamWritePrecondition};

use crate::commands::domain::ScheduleId;

#[derive(Debug, thiserror::Error)]
pub enum WakeupJournalError {
    #[error("wakeup journal record is invalid")]
    InvalidRecord,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedWakeup {
    command_id: CommandId,
    schedule_id: ScheduleId,
    guard: StreamWritePrecondition,
    events: Vec<Event>,
}

impl PreparedWakeup {
    pub fn from_request(
        command_id: CommandId,
        request: &AppendStreamRequest<'_, ScheduleId>,
    ) -> Result<Self, WakeupJournalError> {
        let _ = (command_id, request);
        Err(WakeupJournalError::InvalidRecord)
    }

    pub fn request(&self) -> AppendStreamRequest<'_, ScheduleId> {
        AppendStreamRequest {
            stream_id: &self.schedule_id,
            stream_write_precondition: self.guard,
            events: self.events.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
