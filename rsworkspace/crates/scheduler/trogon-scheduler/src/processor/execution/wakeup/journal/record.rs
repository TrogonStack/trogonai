use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use trogon_decider_runtime::{
    AppendStreamRequest, CommandId, Event, EventId, Headers, StreamPosition, StreamWritePrecondition,
};

use super::WakeupJournalError;
use crate::commands::domain::ScheduleId;

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedWakeup {
    pub(super) command_id: CommandId,
    pub(super) schedule_id: ScheduleId,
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
            || request
                .events
                .iter()
                .enumerate()
                .any(|(index, event)| event.id != command_id.event_id(index) || event.r#type.is_empty())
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

    pub fn command_id(&self) -> CommandId {
        self.command_id
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WakeupJournalEntry {
    prepared: PreparedWakeup,
    revision: u64,
    confirmed: Option<StreamPosition>,
}

impl WakeupJournalEntry {
    pub fn new(
        prepared: PreparedWakeup,
        revision: u64,
        confirmed: Option<StreamPosition>,
    ) -> Result<Self, WakeupJournalError> {
        if revision == 0
            || confirmed.is_some_and(
                |position| matches!(prepared.guard, StreamWritePrecondition::At(guard) if position <= guard),
            )
        {
            return Err(WakeupJournalError::InvalidRecord);
        }
        Ok(Self {
            prepared,
            revision,
            confirmed,
        })
    }

    pub fn prepared(&self) -> &PreparedWakeup {
        &self.prepared
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn confirmed(&self) -> Option<StreamPosition> {
        self.confirmed
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, WakeupJournalError> {
        let guard = match self.prepared.guard {
            StreamWritePrecondition::NoStream => ExactGuard::NoStream,
            StreamWritePrecondition::At(position) => ExactGuard::At(position),
            _ => return Err(WakeupJournalError::InvalidRecord),
        };
        let events = self
            .prepared
            .events
            .iter()
            .map(|event| StoredEvent {
                id: event.id,
                r#type: event.r#type.clone(),
                content: event.content.clone(),
                headers: event
                    .headers
                    .iter()
                    .map(|(name, value)| (name.as_str().to_owned(), value.as_str().to_owned()))
                    .collect(),
            })
            .collect();
        serde_json::to_vec(&StoredWakeup {
            version: 1,
            command_id: self.prepared.command_id,
            schedule_id: self.prepared.schedule_id.storage_key(),
            guard,
            events,
            confirmed: self.confirmed,
        })
        .map_err(|_| WakeupJournalError::InvalidRecord)
    }

    pub(super) fn decode(
        value: &[u8],
        revision: u64,
        command_id: CommandId,
        schedule_id: &ScheduleId,
    ) -> Result<Self, WakeupJournalError> {
        let record: StoredWakeup = serde_json::from_slice(value).map_err(|_| WakeupJournalError::InvalidRecord)?;
        if record.version != 1 || record.command_id != command_id || record.schedule_id != schedule_id.storage_key() {
            return Err(WakeupJournalError::InvalidRecord);
        }
        let guard = match record.guard {
            ExactGuard::NoStream => StreamWritePrecondition::NoStream,
            ExactGuard::At(position) => StreamWritePrecondition::At(position),
        };
        let events = record
            .events
            .into_iter()
            .map(|event| {
                let mut names = HashSet::new();
                if event.headers.iter().any(|(name, _)| !names.insert(name)) {
                    return Err(WakeupJournalError::InvalidRecord);
                }
                let headers = Headers::from_entries(event.headers).map_err(|_| WakeupJournalError::InvalidRecord)?;
                Ok(Event {
                    id: event.id,
                    r#type: event.r#type,
                    content: event.content,
                    headers,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let prepared = PreparedWakeup::from_request(
            command_id,
            &AppendStreamRequest {
                stream_id: schedule_id,
                stream_write_precondition: guard,
                events,
            },
        )?;
        Self::new(prepared, revision, record.confirmed)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredWakeup {
    version: u8,
    command_id: CommandId,
    schedule_id: String,
    guard: ExactGuard,
    events: Vec<StoredEvent>,
    confirmed: Option<StreamPosition>,
}

#[derive(Serialize, Deserialize)]
enum ExactGuard {
    NoStream,
    At(StreamPosition),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredEvent {
    id: EventId,
    r#type: String,
    content: Vec<u8>,
    headers: Vec<(String, String)>,
}
