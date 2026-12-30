use std::collections::BTreeSet;

use async_nats::header::NATS_EXPECTED_STREAM;
use async_nats::jetstream::Context;
use async_nats::jetstream::context::{PublishAckFuture, PublishError};
use async_nats::jetstream::message::OutboundMessage;
use trogon_decider_nats::{StreamStoreError, StreamSubjectResolver, append_stream};
use trogon_decider_runtime::{
    Event, EventDecodeOutcome, EventEncode, EventId, EventType, Evolve, ReadFrom, ReadStreamRequest, StreamPosition,
    StreamRead,
};
use trogon_nats::jetstream::JetStreamPublishMessage;
use trogon_std::{NowV7, UuidV7Generator};

use self::RegistrationStorageError::InvalidRegistration;
use super::{
    AgentRevisionHistory, AgentRevisionHistoryConfig, AgentRevisionHistoryError, AgentRevisionReadError,
    AgentRevisionStreamId, DEFAULT_MAX_AGENT_REVISION_EVENTS, MAX_AGENT_EVENT_BYTES, MAX_AGENT_HISTORY_BYTES,
};
use crate::wire::agent::__buffa::oneof::agent_event::Event as Transition;
use crate::{
    AgentConfigurationArtifactReadError, AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig,
    AgentConfigurationArtifactStoreError, AgentConfigurationArtifactWriteError, AgentConfigurationArtifactWriter,
    AgentRegistryEvent, AgentRegistryState, wire::agent,
};

#[derive(Debug, thiserror::Error)]
pub enum RegistrationStorageError {
    #[error(transparent)]
    History(#[from] AgentRevisionHistoryError),
    #[error(transparent)]
    Read(#[from] AgentRevisionReadError),
    #[error(transparent)]
    Store(#[from] AgentConfigurationArtifactStoreError),
    #[error(transparent)]
    ArtifactRead(#[from] AgentConfigurationArtifactReadError),
    #[error(transparent)]
    ArtifactWrite(#[from] AgentConfigurationArtifactWriteError),
    #[error("registration does not match the Agent, configuration or current history")]
    InvalidRegistration,
    #[error("Agent registry history changed")]
    Conflict,
    #[error("registry append was not confirmed")]
    Append(#[source] StreamStoreError),
}

#[derive(Debug)]
pub struct RegistrationHistory {
    pub events: Vec<agent::AgentEvent>,
    pub position: Option<StreamPosition>,
    encoded_bytes: usize,
}

/// Storage authority for a trusted registration owner. The caller must
/// authorize the mutation and validate the configuration before append.
#[derive(Clone)]
pub struct AgentRegistrationStorage {
    history: AgentRevisionHistory,
    reader: AgentConfigurationArtifactReader,
    writer: AgentConfigurationArtifactWriter,
    publisher: RegistryPublisher,
}

impl AgentRegistrationStorage {
    pub async fn open(
        js: Context,
        config: AgentRevisionHistoryConfig,
        artifacts: AgentConfigurationArtifactStoreConfig,
    ) -> Result<Self, RegistrationStorageError> {
        let publisher = RegistryPublisher {
            js: js.clone(),
            stream: config.stream_name().to_owned(),
        };
        Ok(Self {
            history: AgentRevisionHistory::open(js.clone(), config).await?,
            reader: AgentConfigurationArtifactReader::open(&js, artifacts.clone()).await?,
            writer: AgentConfigurationArtifactWriter::open(js, artifacts).await?,
            publisher,
        })
    }

    pub async fn history(&self, agent_id: &str) -> Result<RegistrationHistory, RegistrationStorageError> {
        let id = AgentRevisionStreamId::new(agent_id)?;
        let (history, _) = load_history(&self.history, &id, DEFAULT_MAX_AGENT_REVISION_EVENTS).await?;
        Ok(history)
    }

    pub async fn lookup(
        &self,
        reference: &agent::AgentConfigurationRef,
    ) -> Result<agent::StoredAgentConfiguration, RegistrationStorageError> {
        Ok(self.reader.lookup(reference).await?)
    }

    /// None requires a new subject. A competing append can leave an
    /// unreferenced immutable artifact, never a revision without its bytes.
    pub async fn append(
        &self,
        agent_id: &str,
        expected: Option<StreamPosition>,
        event: agent::AgentEvent,
        artifact: &agent::StoredAgentConfiguration,
    ) -> Result<StreamPosition, RegistrationStorageError> {
        let id = AgentRevisionStreamId::new(agent_id)?;
        let (history, state) = load_history(&self.history, &id, DEFAULT_MAX_AGENT_REVISION_EVENTS).await?;
        if history.position != expected {
            return Err(RegistrationStorageError::Conflict);
        }
        let event = AgentRegistryEvent(event);
        let envelope = registration_envelope(&id, state, event, artifact)?;
        if history.events.len() as u64 >= DEFAULT_MAX_AGENT_REVISION_EVENTS {
            return Err(AgentRevisionReadError::TooManyEvents.into());
        }
        if history.encoded_bytes.saturating_add(envelope.content.len()) > MAX_AGENT_HISTORY_BYTES {
            return Err(AgentRevisionReadError::HistoryTooLarge.into());
        }

        self.writer.store_once(artifact).await?;
        let current = self
            .history
            .subjects
            .resolve_subject_state(&self.history.stream, &id)
            .await?;
        if current.current_position != expected {
            return Err(RegistrationStorageError::Conflict);
        }
        let guard = expected.map_or(0, StreamPosition::as_u64);
        append_stream(&self.publisher, current.subject, Some(guard), &[envelope])
            .await
            .map_err(|error| match error {
                StreamStoreError::WrongExpectedVersion => RegistrationStorageError::Conflict,
                other => RegistrationStorageError::Append(other),
            })
    }
}

fn registration_envelope(
    id: &AgentRevisionStreamId,
    state: AgentRegistryState,
    event: AgentRegistryEvent,
    artifact: &agent::StoredAgentConfiguration,
) -> Result<Event, RegistrationStorageError> {
    let reference = match event.0.event.as_ref() {
        Some(Transition::AgentProvisioned(e)) if e.agent_id == id.as_str() => &e.configuration_ref,
        Some(Transition::AgentRevisionActivated(e)) if e.revision.reference.agent_id == id.as_str() => {
            &e.revision.reference.configuration
        }
        _ => return Err(InvalidRegistration),
    };
    if reference.configuration_digest != artifact.configuration_digest {
        return Err(InvalidRegistration);
    }
    state
        .evolve(&event)
        .and_then(|next| next.validate())
        .map_err(|_| InvalidRegistration)?;
    let content = event.encode().map_err(|_| InvalidRegistration)?;
    if content.len() > MAX_AGENT_EVENT_BYTES {
        return Err(AgentRevisionReadError::EventTooLarge.into());
    }
    Ok(Event {
        id: EventId::new(UuidV7Generator.now_v7()),
        r#type: event.event_type().map_err(|_| InvalidRegistration)?.to_owned(),
        content,
        headers: Default::default(),
    })
}

#[derive(Clone)]
struct RegistryPublisher {
    js: Context,
    stream: String,
}

impl JetStreamPublishMessage for RegistryPublisher {
    type AckFuture = PublishAckFuture;
    type PublishError = PublishError;

    async fn publish_message(&self, mut message: OutboundMessage) -> Result<PublishAckFuture, PublishError> {
        message
            .headers
            .get_or_insert_default()
            .insert(NATS_EXPECTED_STREAM, self.stream.as_str());
        self.js.publish_message(message).await
    }
}

pub(super) async fn load_history(
    history: &AgentRevisionHistory,
    stream_id: &AgentRevisionStreamId,
    max_events: u64,
) -> Result<(RegistrationHistory, AgentRegistryState), AgentRevisionReadError> {
    let response = history
        .read_stream_bounded(
            ReadStreamRequest {
                stream_id,
                from: ReadFrom::Beginning,
            },
            max_events.saturating_add(1),
        )
        .await?;
    if response.events.len() as u64 > max_events {
        return Err(AgentRevisionReadError::TooManyEvents);
    }
    let mut state = AgentRegistryState::default();
    let mut previous: Option<StreamPosition> = None;
    let mut event_ids = BTreeSet::new();
    let mut total_bytes = 0usize;
    let mut events = Vec::with_capacity(response.events.len());
    for event in response.events {
        total_bytes = total_bytes.saturating_add(event.event.content.len());
        if event.event.content.len() > MAX_AGENT_EVENT_BYTES {
            return Err(AgentRevisionReadError::EventTooLarge);
        }
        if total_bytes > MAX_AGENT_HISTORY_BYTES {
            return Err(AgentRevisionReadError::HistoryTooLarge);
        }
        if event.stream_id != stream_id.as_str()
            || previous.is_some_and(|position| position >= event.stream_position)
            || !event_ids.insert(event.event.id)
        {
            return Err(AgentRevisionReadError::IncompleteHistory);
        }
        let decoded = event
            .decode::<AgentRegistryEvent>()
            .map_err(|error| AgentRevisionReadError::Decode(error.to_string()))?;
        let EventDecodeOutcome::Decoded(decoded) = decoded else {
            return Err(AgentRevisionReadError::UnknownEvent(event.event.r#type));
        };
        state = state
            .evolve(&decoded)
            .map_err(|error| AgentRevisionReadError::Evolve(error.to_string()))?;
        events.push(decoded.0);
        previous = Some(event.stream_position);
    }
    if previous != response.current_position {
        return Err(AgentRevisionReadError::IncompleteHistory);
    }
    state
        .validate()
        .map_err(|error| AgentRevisionReadError::Evolve(error.to_string()))?;
    if state
        .present()
        .is_some_and(|agent| agent.agent_id != stream_id.as_str())
    {
        return Err(AgentRevisionReadError::StreamIdentityMismatch);
    }
    Ok((
        RegistrationHistory {
            events,
            position: previous,
            encoded_bytes: total_bytes,
        },
        state,
    ))
}
