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
        if request.events.is_empty()
            || !matches!(
                request.stream_write_precondition,
                StreamWritePrecondition::NoStream | StreamWritePrecondition::At(_)
            )
            || request.events.iter().enumerate().any(|(index, event)| event.id != command_id.event_id(index))
        {
            return Err(WakeupJournalError::InvalidRecord);
        }
        Ok(Self {
            command_id,
            schedule_id: request.stream_id.clone(),
            guard: request.stream_write_precondition,
            events: request.events.clone(),
        })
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
