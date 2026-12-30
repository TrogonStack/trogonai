//! Authoritative Agent revision reads and trusted writes over protected
//! registry history.
//!
//! [`provision_agent_revision_history_stream`] is the operator/test path that
//! creates or validates the protected stream. [`AgentRevisionWriter`] is the
//! runtime append capability. Opening it never provisions storage. Both the
//! reader and writer bind the same explicit [`AgentRevisionHistoryConfig`] and
//! `{prefix}.{hex(agent_id)}` subject layout. The writer builds contract-shaped
//! `AgentEvent` payloads itself and appends them through the decider runtime.

use std::collections::BTreeSet;

use async_nats::jetstream::{self, stream};
use buffa::{Message as _, MessageName as _};
use trogon_decider_nats::{
    ProtectedHistoryError, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError,
    SubjectState, read_subject_stream, read_subject_stream_bounded, require_protected_history,
    subject_current_position,
};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType, Evolve, ReadFrom,
    ReadStreamRequest, ReadStreamResponse, StreamEvent, StreamPosition, StreamRead,
};
use trogon_nats::DottedNatsToken;
use trogon_nats::jetstream::{is_create_stream_already_exists, is_get_stream_not_found};

use crate::artifact::{AgentConfigurationArtifactReadError, AgentConfigurationArtifactReader};
use crate::wire::{agent, agent_state};

mod constants;
mod writer;

pub use constants::{
    DEFAULT_MAX_AGENT_REVISION_EVENTS, MAX_AGENT_EVENT_BYTES, MAX_AGENT_HISTORY_BYTES, MAX_AGENT_ID_BYTES,
};
use constants::{HISTORY_STREAM_MAX_BYTES, HISTORY_STREAM_MAX_MESSAGES};
pub use writer::{
    ActivateProposalCommand, ActivateRevertCommand, AgentLifecycleCommand, AgentLifecycleWrite, AgentProvisionCommand,
    AgentRevisionWrite, AgentRevisionWriteError, AgentRevisionWriteOutcome, AgentRevisionWriter,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRevisionHistoryConfig {
    stream_name: String,
    subject_prefix: DottedNatsToken,
    minimum_replicas: usize,
}

impl AgentRevisionHistoryConfig {
    /// Binds an Agent registry history to an explicit protected stream and
    /// subject subtree. There is no production default.
    pub fn new(
        stream_name: impl Into<String>,
        subject_prefix: impl AsRef<str>,
        minimum_replicas: usize,
    ) -> Result<Self, AgentRevisionHistoryError> {
        let stream_name = stream_name.into();
        if stream_name.is_empty()
            || stream_name.len() > 128
            || !stream_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            || !(1..=5).contains(&minimum_replicas)
        {
            return Err(AgentRevisionHistoryError::InvalidConfig);
        }
        let subject_prefix =
            DottedNatsToken::new(subject_prefix).map_err(|_| AgentRevisionHistoryError::InvalidConfig)?;
        if subject_prefix.as_str().starts_with('$') {
            return Err(AgentRevisionHistoryError::InvalidConfig);
        }
        Ok(Self {
            stream_name,
            subject_prefix,
            minimum_replicas,
        })
    }

    pub fn stream_name(&self) -> &str {
        &self.stream_name
    }

    pub fn subject_prefix(&self) -> &str {
        self.subject_prefix.as_str()
    }

    pub fn minimum_replicas(&self) -> usize {
        self.minimum_replicas
    }

    pub fn subject_pattern(&self) -> String {
        format!("{}.>", self.subject_prefix)
    }

    /// The one subject layout a real writer must adopt for this reader.
    pub fn subject_for(&self, agent_id: &AgentRevisionStreamId) -> String {
        format!("{}.{}", self.subject_prefix, hex::encode(agent_id.as_str().as_bytes()))
    }

    fn stream_config(&self) -> stream::Config {
        stream::Config {
            name: self.stream_name.clone(),
            subjects: vec![self.subject_pattern()],
            storage: stream::StorageType::File,
            persist_mode: Some(stream::PersistenceMode::Default),
            retention: stream::RetentionPolicy::Limits,
            discard: stream::DiscardPolicy::New,
            max_age: std::time::Duration::ZERO,
            max_bytes: HISTORY_STREAM_MAX_BYTES,
            max_messages: HISTORY_STREAM_MAX_MESSAGES,
            max_message_size: MAX_AGENT_EVENT_BYTES as i32,
            max_messages_per_subject: 0,
            deny_delete: true,
            deny_purge: true,
            allow_rollup: false,
            allow_atomic_publish: true,
            allow_message_ttl: false,
            allow_message_schedules: false,
            allow_message_counter: false,
            no_ack: false,
            sealed: false,
            duplicate_window: std::time::Duration::from_secs(120),
            num_replicas: self.minimum_replicas,
            ..Default::default()
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AgentRevisionHistoryError {
    #[error("invalid Agent revision history configuration")]
    InvalidConfig,
    #[error("invalid Agent identity")]
    InvalidAgentId,
    #[error("Agent revision history storage is missing")]
    MissingStorage,
    #[error("Agent revision history storage is unavailable")]
    Unavailable,
    #[error("Agent revision history is not protected: {0}")]
    Unprotected(#[from] ProtectedHistoryError),
    #[error("Agent revision history profile does not match its explicit configuration")]
    ProfileMismatch,
    #[error("invalid Agent revision subject: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("invalid Agent revision subject scope: {0}")]
    Scope(#[from] SubjectScopeError),
    #[error("failed to read Agent revision history: {0}")]
    Store(#[from] StreamStoreError),
    #[error("cannot inspect Agent revision history: {0}")]
    StreamInfo(#[from] jetstream::stream::InfoError),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentRevisionStreamId(String);

impl AgentRevisionStreamId {
    pub fn new(agent_id: impl Into<String>) -> Result<Self, AgentRevisionHistoryError> {
        let agent_id = agent_id.into();
        if agent_id.is_empty() || agent_id.len() > MAX_AGENT_ID_BYTES || agent_id.chars().any(char::is_control) {
            return Err(AgentRevisionHistoryError::InvalidAgentId);
        }
        Ok(Self(agent_id))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for AgentRevisionStreamId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Resolves the explicit Agent registry subject binding. A writer and reader
/// must use this same binding; the reader never accepts a caller-supplied
/// subject or ownership scope.
#[derive(Clone)]
pub struct AgentRevisionSubjects {
    config: AgentRevisionHistoryConfig,
    scope: SubjectScope,
}

impl AgentRevisionSubjects {
    pub fn new(config: AgentRevisionHistoryConfig) -> Result<Self, AgentRevisionHistoryError> {
        let scope = SubjectScope::new(config.subject_prefix())?;
        Ok(Self { config, scope })
    }

    pub fn subject(&self, agent_id: &AgentRevisionStreamId) -> Result<StreamSubject, AgentRevisionHistoryError> {
        Ok(StreamSubject::new(self.config.subject_for(agent_id))?)
    }
}

impl StreamSubjectResolver<AgentRevisionStreamId> for AgentRevisionSubjects {
    type Error = AgentRevisionHistoryError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &AgentRevisionStreamId,
    ) -> Result<SubjectState, Self::Error> {
        require_current_stream(events_stream, &self.config).await?;
        let subject = self.subject(stream_id)?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

/// Read-only Agent registry history. Opening it never provisions or repairs
/// storage, and every read revalidates the current protected profile.
#[derive(Clone)]
pub struct AgentRevisionHistory {
    stream: jetstream::stream::Stream,
    subjects: AgentRevisionSubjects,
}

impl AgentRevisionHistory {
    pub async fn open(
        js: jetstream::Context,
        config: AgentRevisionHistoryConfig,
    ) -> Result<Self, AgentRevisionHistoryError> {
        let subjects = AgentRevisionSubjects::new(config.clone())?;
        let stream = match js.get_stream(config.stream_name()).await {
            Ok(stream) => stream,
            Err(error) if is_get_stream_not_found(&error) => {
                return Err(AgentRevisionHistoryError::MissingStorage);
            }
            Err(_) => return Err(AgentRevisionHistoryError::Unavailable),
        };
        validate_stream_config(&config, &stream.cached_info().config)?;
        Ok(Self { stream, subjects })
    }

    pub fn config(&self) -> &AgentRevisionHistoryConfig {
        &self.subjects.config
    }

    async fn require_current_profile(&self) -> Result<(), AgentRevisionHistoryError> {
        require_current_stream(&self.stream, &self.subjects.config).await
    }
}

async fn require_current_stream(
    stream: &jetstream::stream::Stream,
    config: &AgentRevisionHistoryConfig,
) -> Result<(), AgentRevisionHistoryError> {
    let info = stream
        .get_info()
        .await
        .map_err(|_| AgentRevisionHistoryError::Unavailable)?;
    if info.created != stream.cached_info().created {
        return Err(AgentRevisionHistoryError::ProfileMismatch);
    }
    validate_stream_config(config, &info.config)
}

impl StreamRead<AgentRevisionStreamId> for AgentRevisionHistory {
    type Error = AgentRevisionHistoryError;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, AgentRevisionStreamId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        let state = self
            .subjects
            .resolve_subject_state(&self.stream, request.stream_id)
            .await?;
        let Some(current_position) = state.current_position else {
            return Ok(ReadStreamResponse {
                current_position: None,
                events: Vec::new(),
            });
        };
        let from = match request.from {
            ReadFrom::Beginning => 1,
            ReadFrom::Position(position) => position.as_u64(),
        };
        let events = read_subject_stream(
            &self.stream,
            request.stream_id.as_str(),
            state.subject.as_str(),
            from,
            current_position.as_u64(),
        )
        .await?;
        self.require_current_profile().await?;
        Ok(ReadStreamResponse {
            current_position: Some(current_position),
            events,
        })
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, AgentRevisionStreamId>,
        max_events: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        let state = self
            .subjects
            .resolve_subject_state(&self.stream, request.stream_id)
            .await?;
        let Some(current_position) = state.current_position else {
            return Ok(ReadStreamResponse {
                current_position: None,
                events: Vec::new(),
            });
        };
        let from = match request.from {
            ReadFrom::Beginning => 1,
            ReadFrom::Position(position) => position.as_u64(),
        };
        let events = read_subject_stream_bounded(
            &self.stream,
            request.stream_id.as_str(),
            state.subject.as_str(),
            from,
            current_position.as_u64(),
            max_events,
        )
        .await?;
        self.require_current_profile().await?;
        Ok(ReadStreamResponse {
            current_position: Some(current_position),
            events,
        })
    }
}

/// Explicit operator/test provisioning. Reader and writer opens never call it.
pub async fn provision_agent_revision_history_stream(
    js: &jetstream::Context,
    config: &AgentRevisionHistoryConfig,
) -> Result<(), AgentRevisionHistoryError> {
    match js.get_stream(config.stream_name()).await {
        Ok(stream) => {
            validate_stream_config(config, &stream.cached_info().config)?;
            return Ok(());
        }
        Err(error) if is_get_stream_not_found(&error) => {}
        Err(_) => return Err(AgentRevisionHistoryError::Unavailable),
    }

    match js.create_stream(config.stream_config()).await {
        Ok(stream) => {
            validate_stream_config(config, &stream.cached_info().config)?;
            Ok(())
        }
        Err(error) if is_create_stream_already_exists(&error) => {
            let stream = js
                .get_stream(config.stream_name())
                .await
                .map_err(|_| AgentRevisionHistoryError::Unavailable)?;
            validate_stream_config(config, &stream.cached_info().config)
        }
        Err(_) => Err(AgentRevisionHistoryError::Unavailable),
    }
}

fn validate_stream_config(
    config: &AgentRevisionHistoryConfig,
    actual: &stream::Config,
) -> Result<(), AgentRevisionHistoryError> {
    require_protected_history(actual)?;
    if actual.name != config.stream_name()
        || actual.subjects.as_slice() != [config.subject_pattern()]
        || actual.max_message_size != MAX_AGENT_EVENT_BYTES as i32
        || actual.max_messages_per_subject > 0
        || actual.discard_new_per_subject
        || actual.max_bytes <= 0
        || actual.max_messages <= 0
        || actual.num_replicas < config.minimum_replicas()
        || actual.allow_message_schedules
        || actual.allow_message_counter
        || actual.persist_mode == Some(stream::PersistenceMode::Async)
        || actual.mirror.is_some()
        || actual.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || actual.subject_transform.is_some()
        || actual.republish.is_some()
        || !actual.template_owner.is_empty()
    {
        return Err(AgentRevisionHistoryError::ProfileMismatch);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AgentRevisionEvolveError {
    #[error("Agent stream already has a genesis event")]
    AlreadyProvisioned,
    #[error("Agent stream has no genesis event")]
    MissingGenesis,
    #[error("Agent event is missing its payload")]
    MissingEvent,
    #[error("Agent event is missing required field '{0}'")]
    MissingField(&'static str),
    #[error("Agent event identity does not match the stream")]
    IdentityMismatch,
    #[error("Agent revision identity is invalid")]
    InvalidRevision,
    #[error("Agent configuration reference is invalid")]
    InvalidConfigurationReference,
    #[error("Agent provisioning id is invalid")]
    InvalidProvisioningId,
    #[error("Agent lifecycle does not allow this event")]
    LifecycleConflict,
    #[error("Agent lifecycle is unknown")]
    UnknownLifecycle,
    #[error("Agent proposal has already activated a revision")]
    ProposalAlreadyActivated,
    #[error("Agent revert does not match an exact retained revision")]
    RevertMismatch,
    #[error("Agent fork origin is invalid")]
    InvalidForkOrigin,
}

/// The registry fold state from the Agent state contract.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRegistryState(pub agent_state::State);

impl Default for AgentRegistryState {
    fn default() -> Self {
        Self(agent_state::State {
            state: Some(agent_state::__buffa::oneof::state::State::Missing(Box::default())),
        })
    }
}

impl AgentRegistryState {
    pub fn present(&self) -> Option<&agent_state::ProvisionedAgent> {
        match self.0.state.as_ref() {
            Some(agent_state::__buffa::oneof::state::State::Present(agent)) => Some(agent),
            _ => None,
        }
    }

    pub fn is_missing(&self) -> bool {
        self.present().is_none()
    }

    pub fn validate(&self) -> Result<(), AgentRevisionEvolveError> {
        match self.present() {
            Some(agent) => validate_provisioned(agent),
            None => Ok(()),
        }
    }

    fn present_mut(&mut self) -> Result<&mut agent_state::ProvisionedAgent, AgentRevisionEvolveError> {
        match self.0.state.as_mut() {
            Some(agent_state::__buffa::oneof::state::State::Present(agent)) => Ok(agent),
            _ => Err(AgentRevisionEvolveError::MissingGenesis),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentRegistryEvent(pub agent::AgentEvent);

impl EventType for AgentRegistryEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.0.event.as_ref() {
            Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioned(_)) => {
                Ok(agent::AgentProvisioned::FULL_NAME)
            }
            Some(agent::__buffa::oneof::agent_event::Event::AgentArchived(_)) => Ok(agent::AgentArchived::FULL_NAME),
            Some(agent::__buffa::oneof::agent_event::Event::AgentAnnotated(_)) => Ok(agent::AgentAnnotated::FULL_NAME),
            Some(agent::__buffa::oneof::agent_event::Event::AgentRevisionActivated(_)) => {
                Ok(agent::AgentRevisionActivated::FULL_NAME)
            }
            Some(agent::__buffa::oneof::agent_event::Event::AgentUnarchived(_)) => {
                Ok(agent::AgentUnarchived::FULL_NAME)
            }
            Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioningCompleted(_)) => {
                Ok(agent::AgentProvisioningCompleted::FULL_NAME)
            }
            Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioningCancelled(_)) => {
                Ok(agent::AgentProvisioningCancelled::FULL_NAME)
            }
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventEncode for AgentRegistryEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.0.event.as_ref() {
            Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioned(event)) => Ok(event.encode_to_vec()),
            Some(agent::__buffa::oneof::agent_event::Event::AgentArchived(event)) => Ok(event.encode_to_vec()),
            Some(agent::__buffa::oneof::agent_event::Event::AgentAnnotated(event)) => Ok(event.encode_to_vec()),
            Some(agent::__buffa::oneof::agent_event::Event::AgentRevisionActivated(event)) => Ok(event.encode_to_vec()),
            Some(agent::__buffa::oneof::agent_event::Event::AgentUnarchived(event)) => Ok(event.encode_to_vec()),
            Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioningCompleted(event)) => {
                Ok(event.encode_to_vec())
            }
            Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioningCancelled(event)) => {
                Ok(event.encode_to_vec())
            }
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for AgentRegistryEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let decoded = if event.event_type == agent::AgentProvisioned::FULL_NAME {
            agent::AgentProvisioned::decode_from_slice(event.payload)
                .map(|event| agent::__buffa::oneof::agent_event::Event::AgentProvisioned(Box::new(event)))
        } else if event.event_type == agent::AgentArchived::FULL_NAME {
            agent::AgentArchived::decode_from_slice(event.payload)
                .map(|event| agent::__buffa::oneof::agent_event::Event::AgentArchived(Box::new(event)))
        } else if event.event_type == agent::AgentAnnotated::FULL_NAME {
            agent::AgentAnnotated::decode_from_slice(event.payload)
                .map(|event| agent::__buffa::oneof::agent_event::Event::AgentAnnotated(Box::new(event)))
        } else if event.event_type == agent::AgentRevisionActivated::FULL_NAME {
            agent::AgentRevisionActivated::decode_from_slice(event.payload)
                .map(|event| agent::__buffa::oneof::agent_event::Event::AgentRevisionActivated(Box::new(event)))
        } else if event.event_type == agent::AgentUnarchived::FULL_NAME {
            agent::AgentUnarchived::decode_from_slice(event.payload)
                .map(|event| agent::__buffa::oneof::agent_event::Event::AgentUnarchived(Box::new(event)))
        } else if event.event_type == agent::AgentProvisioningCompleted::FULL_NAME {
            agent::AgentProvisioningCompleted::decode_from_slice(event.payload)
                .map(|event| agent::__buffa::oneof::agent_event::Event::AgentProvisioningCompleted(Box::new(event)))
        } else if event.event_type == agent::AgentProvisioningCancelled::FULL_NAME {
            agent::AgentProvisioningCancelled::decode_from_slice(event.payload)
                .map(|event| agent::__buffa::oneof::agent_event::Event::AgentProvisioningCancelled(Box::new(event)))
        } else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        match decoded {
            Ok(event) => Ok(EventDecodeOutcome::Decoded(Self(agent::AgentEvent {
                event: Some(event),
            }))),
            Err(error) => Err(EventPayloadError::Decode(error)),
        }
    }
}

impl Evolve<AgentRegistryEvent> for AgentRegistryState {
    type Error = AgentRevisionEvolveError;

    fn evolve(mut self, event: &AgentRegistryEvent) -> Result<Self, Self::Error> {
        match event.0.event.as_ref().ok_or(AgentRevisionEvolveError::MissingEvent)? {
            agent::__buffa::oneof::agent_event::Event::AgentProvisioned(event) => {
                self.provision(event)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentArchived(event) => {
                self.archive(&event.agent_id)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentAnnotated(event) => {
                self.annotate(&event.agent_id)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentRevisionActivated(event) => {
                self.activate(event)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentUnarchived(event) => {
                self.unarchive(&event.agent_id)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentProvisioningCompleted(event) => {
                self.complete_provisioning(&event.agent_id, &event.provisioning_id)?;
            }
            agent::__buffa::oneof::agent_event::Event::AgentProvisioningCancelled(event) => {
                self.cancel_provisioning(&event.agent_id, &event.provisioning_id)?;
            }
        }
        Ok(self)
    }
}

impl AgentRegistryState {
    fn provision(&mut self, event: &agent::AgentProvisioned) -> Result<(), AgentRevisionEvolveError> {
        if !self.is_missing() {
            return Err(AgentRevisionEvolveError::AlreadyProvisioned);
        }
        if event.agent_id.is_empty() || event.parent.is_empty() || event.revision != 1 {
            return Err(AgentRevisionEvolveError::InvalidRevision);
        }
        let configuration = event
            .configuration_ref
            .as_option()
            .ok_or(AgentRevisionEvolveError::MissingField("configuration_ref"))?;
        validate_configuration_ref(configuration)?;
        if !event.public_identity_key.is_set() {
            return Err(AgentRevisionEvolveError::MissingField("public_identity_key"));
        }
        let reference = agent::AgentRevisionRef {
            agent_id: event.agent_id.clone(),
            revision_number: event.revision,
            configuration: event.configuration_ref.clone(),
        };
        validate_revision_ref(&reference)?;
        let fork_origin = match event.fork_origin.as_ref() {
            Some(agent::__buffa::oneof::agent_provisioned::ForkOrigin::ForkedFromRevision(source)) => {
                if source.agent_id == event.agent_id || source.configuration.as_option() != Some(configuration) {
                    return Err(AgentRevisionEvolveError::InvalidForkOrigin);
                }
                validate_revision_ref(source)?;
                Some(agent::__buffa::oneof::agent_revision::ForkOrigin::ForkedFromRevision(
                    source.clone(),
                ))
            }
            Some(agent::__buffa::oneof::agent_provisioned::ForkOrigin::ForkedFromSnapshot(source)) => {
                if source.agent_id == event.agent_id
                    || source.configuration_digest.as_option() != configuration.configuration_digest.as_option()
                {
                    return Err(AgentRevisionEvolveError::InvalidForkOrigin);
                }
                Some(agent::__buffa::oneof::agent_revision::ForkOrigin::ForkedFromSnapshot(
                    source.clone(),
                ))
            }
            None => None,
        };
        let lifecycle = match event.provisioning_id.as_deref() {
            Some(id) if id.trim().is_empty() => {
                return Err(AgentRevisionEvolveError::InvalidProvisioningId);
            }
            Some(_) => agent::AgentLifecycle::Provisioning,
            None => agent::AgentLifecycle::Active,
        };
        let revision = agent::AgentRevision {
            reference: reference.into(),
            source: Some(agent::__buffa::oneof::agent_revision::Source::Provisioning(
                Box::default(),
            )),
            fork_origin,
        };
        let mut provisioned = agent_state::ProvisionedAgent {
            agent_id: event.agent_id.clone(),
            lifecycle: lifecycle.into(),
            revisions: Default::default(),
            provisioning_id: event.provisioning_id.clone(),
        };
        provisioned.revisions.insert(1, revision);
        self.0.state = Some(agent_state::__buffa::oneof::state::State::Present(Box::new(
            provisioned,
        )));
        Ok(())
    }

    fn annotate(&mut self, agent_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Active])?;
        require_identity(agent, agent_id)
    }

    fn archive(&mut self, agent_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Active])?;
        require_identity(agent, agent_id)?;
        agent.lifecycle = agent::AgentLifecycle::Archived.into();
        Ok(())
    }

    fn unarchive(&mut self, agent_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Archived])?;
        require_identity(agent, agent_id)?;
        agent.lifecycle = agent::AgentLifecycle::Active.into();
        Ok(())
    }

    fn activate(&mut self, event: &agent::AgentRevisionActivated) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Active])?;
        let previous = event
            .previous_revision
            .as_option()
            .ok_or(AgentRevisionEvolveError::MissingField("previous_revision"))?;
        let revision = event
            .revision
            .as_option()
            .ok_or(AgentRevisionEvolveError::MissingField("revision"))?;
        let reference = revision
            .reference
            .as_option()
            .ok_or(AgentRevisionEvolveError::MissingField("reference"))?;
        validate_revision_ref(reference)?;
        if reference.agent_id != agent.agent_id {
            return Err(AgentRevisionEvolveError::IdentityMismatch);
        }
        let latest_number = agent.revisions.keys().copied().max().unwrap_or(0);
        let latest = agent
            .revisions
            .get(&latest_number)
            .ok_or(AgentRevisionEvolveError::InvalidRevision)?;
        if latest.reference.as_option() != Some(previous)
            || previous.revision_number.checked_add(1) != Some(reference.revision_number)
            || latest_number.checked_add(1) != Some(reference.revision_number)
            || agent.revisions.contains_key(&reference.revision_number)
        {
            return Err(AgentRevisionEvolveError::InvalidRevision);
        }
        validate_revision_source(agent, reference.revision_number, revision)?;
        agent.revisions.insert(reference.revision_number, revision.clone());
        Ok(())
    }

    fn complete_provisioning(&mut self, agent_id: &str, provisioning_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Provisioning])?;
        require_identity(agent, agent_id)?;
        if agent.provisioning_id.as_deref() != Some(provisioning_id) || provisioning_id.trim().is_empty() {
            return Err(AgentRevisionEvolveError::LifecycleConflict);
        }
        agent.lifecycle = agent::AgentLifecycle::Active.into();
        Ok(())
    }

    fn cancel_provisioning(&mut self, agent_id: &str, provisioning_id: &str) -> Result<(), AgentRevisionEvolveError> {
        let agent = self.present_mut()?;
        require_lifecycle(agent, &[agent::AgentLifecycle::Provisioning])?;
        require_identity(agent, agent_id)?;
        if agent.provisioning_id.as_deref() != Some(provisioning_id) || provisioning_id.trim().is_empty() {
            return Err(AgentRevisionEvolveError::LifecycleConflict);
        }
        agent.lifecycle = agent::AgentLifecycle::ProvisioningCancelled.into();
        Ok(())
    }
}

fn require_lifecycle(
    agent: &agent_state::ProvisionedAgent,
    allowed: &[agent::AgentLifecycle],
) -> Result<agent::AgentLifecycle, AgentRevisionEvolveError> {
    let lifecycle = agent
        .lifecycle
        .as_known()
        .filter(|lifecycle| *lifecycle != agent::AgentLifecycle::Unspecified)
        .ok_or(AgentRevisionEvolveError::UnknownLifecycle)?;
    if !allowed.contains(&lifecycle) {
        return Err(AgentRevisionEvolveError::LifecycleConflict);
    }
    Ok(lifecycle)
}

fn require_identity(agent: &agent_state::ProvisionedAgent, agent_id: &str) -> Result<(), AgentRevisionEvolveError> {
    if agent.agent_id != agent_id {
        return Err(AgentRevisionEvolveError::IdentityMismatch);
    }
    Ok(())
}

fn validate_configuration_ref(reference: &agent::AgentConfigurationRef) -> Result<(), AgentRevisionEvolveError> {
    let digest = reference
        .configuration_digest
        .as_option()
        .ok_or(AgentRevisionEvolveError::InvalidConfigurationReference)?;
    if digest.algorithm != "sha256" || digest.value.len() != 32 {
        return Err(AgentRevisionEvolveError::InvalidConfigurationReference);
    }
    Ok(())
}

fn validate_revision_ref(reference: &agent::AgentRevisionRef) -> Result<(), AgentRevisionEvolveError> {
    if reference.agent_id.is_empty() || reference.revision_number == 0 {
        return Err(AgentRevisionEvolveError::InvalidRevision);
    }
    validate_configuration_ref(
        reference
            .configuration
            .as_option()
            .ok_or(AgentRevisionEvolveError::InvalidConfigurationReference)?,
    )
}

fn validate_revision_source(
    agent: &agent_state::ProvisionedAgent,
    revision_number: u64,
    revision: &agent::AgentRevision,
) -> Result<(), AgentRevisionEvolveError> {
    if revision.fork_origin.is_some() {
        return Err(AgentRevisionEvolveError::InvalidForkOrigin);
    }
    match revision.source.as_ref() {
        Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(proposal_id)) => {
            if proposal_id.is_empty()
                || agent.revisions.values().any(|existing| {
                    matches!(
                        existing.source.as_ref(),
                        Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(existing_id))
                            if existing_id == proposal_id
                    )
                })
            {
                return Err(AgentRevisionEvolveError::ProposalAlreadyActivated);
            }
        }
        Some(agent::__buffa::oneof::agent_revision::Source::RevertOfRevision(target)) => {
            let reference = revision
                .reference
                .as_option()
                .ok_or(AgentRevisionEvolveError::InvalidRevision)?;
            let retained = agent
                .revisions
                .get(&target.revision_number)
                .ok_or(AgentRevisionEvolveError::RevertMismatch)?;
            if target.agent_id != agent.agent_id
                || target.revision_number == 0
                || target.revision_number >= revision_number
                || retained.reference.as_option() != Some(target.as_ref())
                || target.configuration.as_option() != reference.configuration.as_option()
            {
                return Err(AgentRevisionEvolveError::RevertMismatch);
            }
        }
        _ => return Err(AgentRevisionEvolveError::InvalidRevision),
    }
    Ok(())
}

fn validate_provisioned(agent: &agent_state::ProvisionedAgent) -> Result<(), AgentRevisionEvolveError> {
    if agent.agent_id.is_empty() {
        return Err(AgentRevisionEvolveError::InvalidRevision);
    }
    let lifecycle = require_lifecycle(
        agent,
        &[
            agent::AgentLifecycle::Active,
            agent::AgentLifecycle::Archived,
            agent::AgentLifecycle::Provisioning,
            agent::AgentLifecycle::ProvisioningCancelled,
        ],
    )?;
    if agent.revisions.is_empty()
        || agent
            .revisions
            .keys()
            .any(|number| *number == 0 || *number > agent.revisions.len() as u64)
    {
        return Err(AgentRevisionEvolveError::InvalidRevision);
    }
    if let Some(provisioning_id) = agent.provisioning_id.as_deref()
        && provisioning_id.trim().is_empty()
    {
        return Err(AgentRevisionEvolveError::InvalidProvisioningId);
    }
    if matches!(
        lifecycle,
        agent::AgentLifecycle::Provisioning | agent::AgentLifecycle::ProvisioningCancelled
    ) && (agent.provisioning_id.is_none() || agent.revisions.len() != 1)
    {
        return Err(AgentRevisionEvolveError::InvalidRevision);
    }
    let mut proposals = BTreeSet::new();
    for number in 1..=agent.revisions.len() as u64 {
        let revision = agent
            .revisions
            .get(&number)
            .ok_or(AgentRevisionEvolveError::InvalidRevision)?;
        let reference = revision
            .reference
            .as_option()
            .ok_or(AgentRevisionEvolveError::InvalidRevision)?;
        validate_revision_ref(reference)?;
        if reference.agent_id != agent.agent_id || reference.revision_number != number {
            return Err(AgentRevisionEvolveError::InvalidRevision);
        }
        match revision.source.as_ref() {
            Some(agent::__buffa::oneof::agent_revision::Source::Provisioning(_)) if number == 1 => {}
            Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(proposal_id))
                if number > 1 && !proposal_id.is_empty() =>
            {
                if !proposals.insert(proposal_id.as_str()) {
                    return Err(AgentRevisionEvolveError::ProposalAlreadyActivated);
                }
            }
            Some(agent::__buffa::oneof::agent_revision::Source::RevertOfRevision(target)) if number > 1 => {
                let retained = agent
                    .revisions
                    .get(&target.revision_number)
                    .ok_or(AgentRevisionEvolveError::RevertMismatch)?;
                if target.agent_id != agent.agent_id
                    || target.revision_number == 0
                    || target.revision_number >= number
                    || retained.reference.as_option() != Some(target.as_ref())
                    || target.configuration.as_option() != reference.configuration.as_option()
                {
                    return Err(AgentRevisionEvolveError::RevertMismatch);
                }
            }
            _ => return Err(AgentRevisionEvolveError::InvalidRevision),
        }
        match revision.fork_origin.as_ref() {
            Some(agent::__buffa::oneof::agent_revision::ForkOrigin::ForkedFromRevision(source)) if number == 1 => {
                validate_revision_ref(source)?;
                if source.agent_id == agent.agent_id
                    || source.configuration.as_option() != reference.configuration.as_option()
                {
                    return Err(AgentRevisionEvolveError::InvalidForkOrigin);
                }
            }
            Some(agent::__buffa::oneof::agent_revision::ForkOrigin::ForkedFromSnapshot(source)) if number == 1 => {
                if source.agent_id == agent.agent_id
                    || source.configuration_digest.as_option()
                        != reference
                            .configuration
                            .as_option()
                            .and_then(|configuration| configuration.configuration_digest.as_option())
                {
                    return Err(AgentRevisionEvolveError::InvalidForkOrigin);
                }
            }
            Some(_) => return Err(AgentRevisionEvolveError::InvalidForkOrigin),
            None => {}
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentRevisionRead {
    reference: agent::AgentRevisionRef,
    revision: agent::AgentRevision,
    configuration: agent::AgentConfigurationRef,
    lifecycle: agent::AgentLifecycle,
}

impl AgentRevisionRead {
    fn from_parts(
        reference: agent::AgentRevisionRef,
        revision: agent::AgentRevision,
        configuration: agent::AgentConfigurationRef,
        lifecycle: agent::AgentLifecycle,
    ) -> Self {
        Self {
            reference,
            revision,
            configuration,
            lifecycle,
        }
    }

    pub fn reference(&self) -> &agent::AgentRevisionRef {
        &self.reference
    }

    pub fn revision(&self) -> &agent::AgentRevision {
        &self.revision
    }

    pub fn lifecycle(&self) -> agent::AgentLifecycle {
        self.lifecycle
    }

    pub fn configuration(&self) -> &agent::AgentConfigurationRef {
        &self.configuration
    }

    pub fn require_active(&self) -> Result<(), AgentRevisionReadError> {
        if self.lifecycle != agent::AgentLifecycle::Active {
            return Err(AgentRevisionReadError::LifecycleNotActive);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentRevisionConfiguration {
    revision: AgentRevisionRead,
    artifact: agent::StoredAgentConfiguration,
}

impl AgentRevisionConfiguration {
    pub fn revision(&self) -> &AgentRevisionRead {
        &self.revision
    }

    pub fn artifact(&self) -> &agent::StoredAgentConfiguration {
        &self.artifact
    }

    pub fn configuration_bytes(&self) -> &[u8] {
        &self.artifact.configuration_bytes
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AgentRevisionReadError {
    #[error("invalid AgentRevisionRef")]
    InvalidReference,
    #[error("Agent registry history is missing")]
    MissingHistory,
    #[error("Agent registry history exceeds the bounded read limit")]
    TooManyEvents,
    #[error("Agent registry event exceeds the bounded read limit")]
    EventTooLarge,
    #[error("Agent registry history exceeds the bounded byte limit")]
    HistoryTooLarge,
    #[error("Agent registry history is incomplete")]
    IncompleteHistory,
    #[error("Agent revision was not found in its registry history")]
    RevisionNotFound,
    #[error("Agent revision does not match its authoritative registry history")]
    RevisionMismatch,
    #[error("Agent lifecycle is not ACTIVE")]
    LifecycleNotActive,
    #[error("Agent event type '{0}' is not owned by the registry stream")]
    UnknownEvent(String),
    #[error("Agent event payload is invalid: {0}")]
    Decode(String),
    #[error("Agent registry history is invalid: {0}")]
    Evolve(String),
    #[error("Agent registry history belongs to a different Agent")]
    StreamIdentityMismatch,
    #[error("no Agent configuration artifact reader is attached")]
    ConfigurationUnavailable,
    #[error(transparent)]
    History(#[from] AgentRevisionHistoryError),
    #[error(transparent)]
    Artifact(#[from] AgentConfigurationArtifactReadError),
}

/// Reads exact Agent revisions from protected registry history. An optional
/// independently opened artifact reader supplies only the original
/// configuration bytes; it never supplies revision or lifecycle authority.
#[derive(Clone)]
pub struct AgentRevisionReader {
    history: AgentRevisionHistory,
    artifacts: Option<AgentConfigurationArtifactReader>,
    max_events: u64,
}

impl AgentRevisionReader {
    pub async fn open(
        js: jetstream::Context,
        config: AgentRevisionHistoryConfig,
    ) -> Result<Self, AgentRevisionReadError> {
        let history = AgentRevisionHistory::open(js, config).await?;
        Ok(Self {
            history,
            artifacts: None,
            max_events: DEFAULT_MAX_AGENT_REVISION_EVENTS,
        })
    }

    pub fn with_max_events(mut self, max_events: u64) -> Self {
        self.max_events = max_events;
        self
    }

    pub fn with_artifact_reader(mut self, artifacts: AgentConfigurationArtifactReader) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    pub fn history(&self) -> &AgentRevisionHistory {
        &self.history
    }

    /// Resolves the exact revision recorded in complete protected history.
    pub async fn resolve(
        &self,
        agent_id: &str,
        revision_number: u64,
    ) -> Result<AgentRevisionRead, AgentRevisionReadError> {
        if revision_number == 0 {
            return Err(AgentRevisionReadError::InvalidReference);
        }
        let stream_id = AgentRevisionStreamId::new(agent_id)?;
        self.read_revision(&stream_id, revision_number).await
    }

    /// Reads the latest revision, current lifecycle and stream position in
    /// one replay, even for an archived Agent. Use the position as
    /// [`AgentLifecycleCommand::expected_position`] for a new command.
    pub async fn head(&self, agent_id: &str) -> Result<(AgentRevisionRead, StreamPosition), AgentRevisionReadError> {
        let stream_id = AgentRevisionStreamId::new(agent_id)?;
        let replayed = replay_registry(&self.history, &stream_id, self.max_events).await?;
        let Some(agent) = replayed.state.present() else {
            return Err(AgentRevisionReadError::MissingHistory);
        };
        let latest_number = agent
            .revisions
            .keys()
            .copied()
            .max()
            .ok_or(AgentRevisionReadError::MissingHistory)?;
        let read = replayed.revision(latest_number)?;
        let position = replayed
            .current_position
            .ok_or(AgentRevisionReadError::MissingHistory)?;
        Ok((read, position))
    }

    /// Verifies that the complete reference, including its exact
    /// configuration digest, is the one recorded for this revision.
    pub async fn read(&self, reference: &agent::AgentRevisionRef) -> Result<AgentRevisionRead, AgentRevisionReadError> {
        let stream_id = AgentRevisionStreamId::new(reference.agent_id.clone())?;
        if reference.revision_number == 0 {
            return Err(AgentRevisionReadError::InvalidReference);
        }
        validate_configuration_ref(
            reference
                .configuration
                .as_option()
                .ok_or(AgentRevisionReadError::InvalidReference)?,
        )
        .map_err(|_| AgentRevisionReadError::InvalidReference)?;
        let read = self.read_revision(&stream_id, reference.revision_number).await?;
        if read.reference() != reference {
            return Err(AgentRevisionReadError::RevisionMismatch);
        }
        Ok(read)
    }

    pub async fn read_active(
        &self,
        reference: &agent::AgentRevisionRef,
    ) -> Result<AgentRevisionRead, AgentRevisionReadError> {
        let read = self.read(reference).await?;
        read.require_active()?;
        Ok(read)
    }

    /// Resolves the exact revision and its original configuration bytes. The
    /// artifact reader is only a content-addressed byte lookup.
    pub async fn read_configuration(
        &self,
        reference: &agent::AgentRevisionRef,
    ) -> Result<AgentRevisionConfiguration, AgentRevisionReadError> {
        let revision = self.read(reference).await?;
        self.join_configuration(revision).await
    }

    pub async fn read_active_configuration(
        &self,
        reference: &agent::AgentRevisionRef,
    ) -> Result<AgentRevisionConfiguration, AgentRevisionReadError> {
        let revision = self.read_active(reference).await?;
        self.join_configuration(revision).await
    }

    async fn join_configuration(
        &self,
        revision: AgentRevisionRead,
    ) -> Result<AgentRevisionConfiguration, AgentRevisionReadError> {
        let artifacts = self
            .artifacts
            .as_ref()
            .ok_or(AgentRevisionReadError::ConfigurationUnavailable)?;
        let artifact = artifacts.lookup(revision.configuration()).await?;
        Ok(AgentRevisionConfiguration { revision, artifact })
    }

    async fn read_revision(
        &self,
        stream_id: &AgentRevisionStreamId,
        revision_number: u64,
    ) -> Result<AgentRevisionRead, AgentRevisionReadError> {
        let replayed = replay_registry(&self.history, stream_id, self.max_events).await?;
        replayed.revision(revision_number)
    }

    // Genesis identifies the original placement. The caller separately
    // authorizes current placement and access to the Session.
    pub(crate) async fn read_active_configuration_for_project(
        &self,
        reference: &agent::AgentRevisionRef,
        project_id: &str,
    ) -> Result<(AgentRevisionConfiguration, u64), AgentRevisionReadError> {
        let stream_id = AgentRevisionStreamId::new(reference.agent_id.clone())?;
        let replayed = replay_registry(&self.history, &stream_id, self.max_events).await?;
        let revision = replayed.revision(reference.revision_number)?;
        if replayed.parent.as_deref() != Some(project_id) || revision.reference() != reference {
            return Err(AgentRevisionReadError::RevisionMismatch);
        }
        revision.require_active()?;
        Ok((self.join_configuration(revision).await?, replayed.last_archive))
    }
}

impl ReplayedAgentRegistry {
    fn revision(&self, revision_number: u64) -> Result<AgentRevisionRead, AgentRevisionReadError> {
        let Some(agent) = self.state.present() else {
            return Err(AgentRevisionReadError::MissingHistory);
        };
        let lifecycle = agent
            .lifecycle
            .as_known()
            .filter(|lifecycle| *lifecycle != agent::AgentLifecycle::Unspecified)
            .ok_or_else(|| AgentRevisionReadError::Evolve("unknown Agent lifecycle".into()))?;
        let revision = agent
            .revisions
            .get(&revision_number)
            .cloned()
            .ok_or(AgentRevisionReadError::RevisionNotFound)?;
        let reference = revision
            .reference
            .as_option()
            .cloned()
            .ok_or(AgentRevisionReadError::RevisionNotFound)?;
        let configuration = reference
            .configuration
            .as_option()
            .cloned()
            .ok_or(AgentRevisionReadError::RevisionNotFound)?;
        Ok(AgentRevisionRead::from_parts(
            reference,
            revision,
            configuration,
            lifecycle,
        ))
    }
}

#[derive(Clone, Debug)]
struct ReplayedAgentRegistry {
    parent: Option<String>,
    last_archive: u64,
    state: AgentRegistryState,
    current_position: Option<StreamPosition>,
    events: Vec<StreamEvent>,
}

async fn replay_registry(
    history: &AgentRevisionHistory,
    stream_id: &AgentRevisionStreamId,
    max_events: u64,
) -> Result<ReplayedAgentRegistry, AgentRevisionReadError> {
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
    if response.events.is_empty() {
        return if response.current_position.is_some() {
            Err(AgentRevisionReadError::IncompleteHistory)
        } else {
            Ok(ReplayedAgentRegistry {
                parent: None,
                last_archive: 0,
                state: AgentRegistryState::default(),
                current_position: None,
                events: Vec::new(),
            })
        };
    }
    let mut parent = None;
    let mut last_archive = 0;
    let mut state = AgentRegistryState::default();
    let mut previous: Option<StreamPosition> = None;
    let mut event_ids = BTreeSet::new();
    let mut total_bytes = 0usize;
    for event in &response.events {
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
            return Err(AgentRevisionReadError::UnknownEvent(event.event.r#type.clone()));
        };
        match &decoded.0.event {
            Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioned(genesis)) => {
                parent = Some(genesis.parent.clone())
            }
            Some(agent::__buffa::oneof::agent_event::Event::AgentArchived(_)) => {
                last_archive = event.stream_position.as_u64()
            }
            _ => {}
        }
        state = state
            .evolve(&decoded)
            .map_err(|error| AgentRevisionReadError::Evolve(error.to_string()))?;
        previous = Some(event.stream_position);
    }
    if previous != response.current_position {
        return Err(AgentRevisionReadError::IncompleteHistory);
    }
    state
        .validate()
        .map_err(|error| AgentRevisionReadError::Evolve(error.to_string()))?;
    let agent = state.present().ok_or(AgentRevisionReadError::MissingHistory)?;
    if agent.agent_id != stream_id.as_str() {
        return Err(AgentRevisionReadError::StreamIdentityMismatch);
    }
    Ok(ReplayedAgentRegistry {
        parent,
        last_archive,
        state,
        current_position: response.current_position,
        events: response.events,
    })
}
