use trogon_decider_runtime::{AppendStreamRequest, CommandId, Event, StreamPosition, StreamWritePrecondition};

use crate::commands::domain::ScheduleId;

#[derive(Debug, thiserror::Error)]
pub enum WakeupJournalError {
    #[error("wakeup journal record is invalid")]
    InvalidRecord,
    #[error("wakeup journal backend is unavailable")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct WakeupJournalEntry {
    prepared: PreparedWakeup,
    revision: u64,
    confirmed: Option<StreamPosition>,
}

impl WakeupJournalEntry {
    pub fn new(prepared: PreparedWakeup, revision: u64, confirmed: Option<StreamPosition>) -> Result<Self, WakeupJournalError> {
        if revision == 0 || confirmed.is_some_and(|position| matches!(prepared.guard, StreamWritePrecondition::At(guard) if position <= guard)) {
            return Err(WakeupJournalError::InvalidRecord);
        }
        Ok(Self { prepared, revision, confirmed })
    }
    pub fn prepared(&self) -> &PreparedWakeup { &self.prepared }
    pub fn revision(&self) -> u64 { self.revision }
    pub fn confirmed(&self) -> Option<StreamPosition> { self.confirmed }
}

pub trait WakeupAppendJournal: Send + Sync {
    fn load(&self, command_id: CommandId, schedule_id: &ScheduleId)
        -> impl std::future::Future<Output = Result<Option<WakeupJournalEntry>, WakeupJournalError>> + Send;
    fn prepare(&self, prepared: PreparedWakeup)
        -> impl std::future::Future<Output = Result<WakeupJournalEntry, WakeupJournalError>> + Send;
    fn confirm(&self, entry: &WakeupJournalEntry, position: StreamPosition)
        -> impl std::future::Future<Output = Result<WakeupJournalEntry, WakeupJournalError>> + Send;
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
