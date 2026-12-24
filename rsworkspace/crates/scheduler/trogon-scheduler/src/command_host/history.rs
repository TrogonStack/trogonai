//! Resolve an accepted retry from the same history the decider will fold.
//! The four external commands each append one event. A snapshot alone cannot
//! prove that a pause was accepted before a later resume.

mod routed;

use std::sync::OnceLock;
use trogon_decider_nats_server::CommandRequest;
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, CommandId, ReadFrom, ReadStreamRequest, ReadStreamResponse,
    StreamAppend, StreamEvent, StreamRead, StreamWritePrecondition,
};
use uuid::Uuid;

use crate::SchedulerError;
use crate::commands::domain::ScheduleId;
use crate::constants::COMMAND_FINGERPRINT;
use crate::store::EventStore;

pub use routed::{RouteError, RoutedDecider};

pub(super) struct CommandHistory<'a> {
    store: &'a EventStore,
    id: &'a ScheduleId,
    input: &'a CommandRequest,
    route: Option<&'a RoutedDecider>,
    replay: OnceLock<ReadStreamResponse>,
    pub(super) command_id: CommandId,
    pub(super) digest: String,
}

impl<'a> CommandHistory<'a> {
    pub(super) fn new(
        store: &'a EventStore,
        id: &'a ScheduleId,
        input: &'a CommandRequest,
        digest: String,
        route: Option<&'a RoutedDecider>,
    ) -> Self {
        // JetStream deduplicates across an entire stream. A caller's key is
        // only meaningful within its own schedule.
        let command_id = input.command_id().map_or_else(
            || CommandId::new(Uuid::now_v7()),
            |key| CommandId::derive(id.as_uuid(), key.as_uuid().as_bytes()),
        );
        Self {
            store,
            id,
            input,
            route,
            replay: OnceLock::new(),
            command_id,
            digest,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum HistoryError {
    #[error(transparent)]
    Store(#[from] SchedulerError),
    #[error("routed Scheduler decision differs from the authorized command")]
    Mismatch,
    #[error("routed Scheduler component unavailable")]
    Unavailable,
    #[error("schedule already exists")]
    AlreadyExists,
    #[error("a command_id cannot name two different requests on one schedule")]
    ReusedKey,
    #[error("command already accepted")]
    Accepted(Box<StreamEvent>),
}

impl StreamRead<ScheduleId> for CommandHistory<'_> {
    type Error = HistoryError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, ScheduleId>) -> Result<ReadStreamResponse, Self::Error> {
        let history = self.read_accepted(request).await?;
        if self.route.is_some() {
            self.replay.set(history.clone()).map_err(|_| HistoryError::Mismatch)?;
        }
        Ok(history)
    }
}

impl CommandHistory<'_> {
    async fn read_accepted(
        &self,
        request: ReadStreamRequest<'_, ScheduleId>,
    ) -> Result<ReadStreamResponse, HistoryError> {
        let history = self.store.read_stream(request).await?;
        let event_id = self.command_id.event_id(0);
        if let Some(previous) = history.events.iter().find(|record| record.event.id == event_id) {
            if previous.event.headers.get_str(COMMAND_FINGERPRINT) != Some(self.digest.as_str()) {
                return Err(HistoryError::ReusedKey);
            }
            return Err(HistoryError::Accepted(Box::new(previous.clone())));
        }
        Ok(history)
    }
}

impl StreamAppend<ScheduleId> for CommandHistory<'_> {
    type Error = HistoryError;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, ScheduleId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        match self.route {
            Some(route) => self.guest_append(route, request).await,
            None => self.commit(request).await,
        }
    }
}

impl CommandHistory<'_> {
    async fn commit(&self, request: AppendStreamRequest<'_, ScheduleId>) -> Result<AppendStreamResponse, HistoryError> {
        let id = request.stream_id;
        let create = request.stream_write_precondition == StreamWritePrecondition::NoStream;
        let error = match self.store.append_stream(request).await {
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        // Create skips replay under NoStream. A concurrent retry can also
        // commit between the read and append of a later lifecycle command.
        let history = self
            .read_accepted(ReadStreamRequest {
                stream_id: id,
                from: ReadFrom::Beginning,
            })
            .await?;
        if create && history.current_position.is_some() {
            return Err(HistoryError::AlreadyExists);
        }
        Err(HistoryError::Store(error))
    }
}
