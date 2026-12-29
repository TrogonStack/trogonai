//! Trusted runtime writer for protected Agent registry history.
//!
//! Opening this writer never provisions or repairs the stream. Operator and
//! test code must call [`super::provision_agent_revision_history_stream`]
//! separately. The writer builds protobuf Agent events itself from typed
//! commands, looks up the original configuration artifact independently before
//! recording a revision, and appends through the decider runtime under exact
//! revision and subject-sequence preconditions. Archive and unarchive skip
//! artifact lookup and fence on the observed per-Agent stream position instead.
//! Successful and uncertain publishes are accepted only after a verified
//! re-read of the exact recorded event.

use trogon_decider_nats::{StreamStoreError, StreamSubject, append_stream};
use trogon_decider_runtime::{
    CommandId, Event, EventDecodeOutcome, EventEncode, EventType, Evolve, Headers, StreamEvent, StreamPosition,
    StreamWritePrecondition,
};

use crate::artifact::AgentConfigurationArtifactReader;
use crate::wire::agent;

use super::{
    AgentRegistryEvent, AgentRegistryState, AgentRevisionEvolveError, AgentRevisionHistory, AgentRevisionHistoryConfig,
    AgentRevisionHistoryError, AgentRevisionRead, AgentRevisionReadError, AgentRevisionStreamId,
    DEFAULT_MAX_AGENT_REVISION_EVENTS, MAX_AGENT_EVENT_BYTES, MAX_AGENT_HISTORY_BYTES, replay_registry,
    validate_configuration_ref, validate_revision_ref,
};

/// Outcome of a trusted Agent registry write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentRevisionWriteOutcome {
    /// The command's event was newly appended.
    Applied,
    /// A retry found the exact prior append already committed.
    AlreadyApplied,
}

/// Successful trusted write, including the exact recorded revision.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRevisionWrite {
    outcome: AgentRevisionWriteOutcome,
    revision: AgentRevisionRead,
    stream_position: StreamPosition,
}

impl AgentRevisionWrite {
    pub fn outcome(&self) -> AgentRevisionWriteOutcome {
        self.outcome
    }

    pub fn revision(&self) -> &AgentRevisionRead {
        &self.revision
    }

    pub fn stream_position(&self) -> StreamPosition {
        self.stream_position
    }
}

/// Fail-closed errors for trusted Agent registry writes.
#[derive(Debug, thiserror::Error)]
pub enum AgentRevisionWriteError {
    #[error("invalid Agent registry write command")]
    InvalidCommand,
    #[error("Agent stream already has a genesis event")]
    AlreadyProvisioned,
    #[error("Agent revision precondition does not match the authoritative registry head")]
    StaleRevision,
    #[error("Agent registry write conflicts with an existing revision or proposal")]
    Conflict,
    #[error("Agent lifecycle does not allow this write")]
    LifecycleConflict,
    #[error("the Agent registry write was not acknowledged")]
    Unacknowledged,
    #[error("Agent event payload is invalid: {0}")]
    Encode(String),
    #[error("Agent registry decide failed: {0}")]
    Evolve(String),
    #[error(transparent)]
    Read(#[from] AgentRevisionReadError),
    #[error(transparent)]
    History(#[from] AgentRevisionHistoryError),
    #[error(transparent)]
    Artifact(#[from] crate::artifact::AgentConfigurationArtifactReadError),
}

/// Genesis command for an Agent registry stream. The writer builds the
/// `AgentProvisioned` event; callers never supply event bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentProvisionCommand {
    pub command_id: CommandId,
    pub agent_id: String,
    pub display_name: String,
    pub parent: String,
    pub configuration: agent::AgentConfigurationRef,
    pub public_identity_key: agent::Ed25519PublicJwk,
    pub provisioning_id: Option<String>,
    pub fork_origin: Option<agent::__buffa::oneof::agent_provisioned::ForkOrigin>,
}

/// Activates the next revision from an approved proposal id.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivateProposalCommand {
    pub command_id: CommandId,
    pub previous_revision: agent::AgentRevisionRef,
    pub configuration: agent::AgentConfigurationRef,
    pub proposal_id: String,
}

/// Activates the next revision by reverting to an exact retained revision.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivateRevertCommand {
    pub command_id: CommandId,
    pub previous_revision: agent::AgentRevisionRef,
    pub revert_of: agent::AgentRevisionRef,
}

/// Archives or unarchives an Agent against an exact observed per-Agent stream
/// position. A retry must preserve both the command ID and the position.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentLifecycleCommand {
    pub command_id: CommandId,
    pub agent_id: String,
    pub expected_position: StreamPosition,
}

/// The original position and outcome of a lifecycle command.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentLifecycleWrite {
    outcome: AgentRevisionWriteOutcome,
    stream_position: StreamPosition,
}

impl AgentLifecycleWrite {
    pub fn outcome(&self) -> AgentRevisionWriteOutcome {
        self.outcome
    }

    pub fn stream_position(&self) -> StreamPosition {
        self.stream_position
    }
}

/// Trusted runtime writer for Agent registry history. Possessing this writer
/// and its JetStream credentials is the append authority represented here.
/// Caller identity, proposal admission, and Session authority remain outside
/// this type.
#[derive(Clone)]
pub struct AgentRevisionWriter {
    js: async_nats::jetstream::Context,
    history: AgentRevisionHistory,
    artifacts: AgentConfigurationArtifactReader,
    max_events: u64,
}

impl AgentRevisionWriter {
    /// Opens an existing protected registry history. Never provisions storage.
    pub async fn open(
        js: async_nats::jetstream::Context,
        config: AgentRevisionHistoryConfig,
        artifacts: AgentConfigurationArtifactReader,
    ) -> Result<Self, AgentRevisionWriteError> {
        let history = AgentRevisionHistory::open(js.clone(), config).await?;
        Ok(Self {
            js,
            history,
            artifacts,
            max_events: DEFAULT_MAX_AGENT_REVISION_EVENTS,
        })
    }

    pub fn with_max_events(mut self, max_events: u64) -> Self {
        self.max_events = max_events.min(DEFAULT_MAX_AGENT_REVISION_EVENTS);
        self
    }

    pub fn history(&self) -> &AgentRevisionHistory {
        &self.history
    }

    pub fn artifacts(&self) -> &AgentConfigurationArtifactReader {
        &self.artifacts
    }

    /// Records genesis revision 1 after proving the original configuration
    /// artifact is independently readable.
    pub async fn provision(
        &self,
        command: AgentProvisionCommand,
    ) -> Result<AgentRevisionWrite, AgentRevisionWriteError> {
        let stream_id = AgentRevisionStreamId::new(command.agent_id.clone())?;
        validate_configuration_ref(&command.configuration).map_err(map_evolve)?;
        if command.agent_id.is_empty()
            || command.display_name.is_empty()
            || command.parent.is_empty()
            || command
                .provisioning_id
                .as_deref()
                .is_some_and(|id| id.trim().is_empty())
        {
            return Err(AgentRevisionWriteError::InvalidCommand);
        }
        self.artifacts.lookup(&command.configuration).await?;

        let event = AgentRegistryEvent(agent::AgentEvent {
            event: Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioned(Box::new(
                agent::AgentProvisioned {
                    agent_id: command.agent_id.clone(),
                    display_name: command.display_name,
                    parent: command.parent,
                    revision: 1,
                    annotations: Default::default(),
                    configuration_ref: command.configuration.clone().into(),
                    public_identity_key: command.public_identity_key.into(),
                    provisioning_id: command.provisioning_id,
                    fork_origin: command.fork_origin,
                },
            ))),
        });
        self.commit(
            command.command_id,
            &stream_id,
            event,
            StreamWritePrecondition::NoStream,
            expected_empty,
        )
        .await
    }

    /// Records the next revision from an approved proposal after proving the
    /// original configuration artifact and the exact previous revision head.
    pub async fn activate_proposal(
        &self,
        command: ActivateProposalCommand,
    ) -> Result<AgentRevisionWrite, AgentRevisionWriteError> {
        if command.proposal_id.is_empty() {
            return Err(AgentRevisionWriteError::InvalidCommand);
        }
        validate_revision_ref(&command.previous_revision).map_err(map_evolve)?;
        validate_configuration_ref(&command.configuration).map_err(map_evolve)?;
        let stream_id = AgentRevisionStreamId::new(command.previous_revision.agent_id.clone())?;
        self.artifacts.lookup(&command.configuration).await?;

        let next_number = command
            .previous_revision
            .revision_number
            .checked_add(1)
            .ok_or(AgentRevisionWriteError::InvalidCommand)?;
        let reference = agent::AgentRevisionRef {
            agent_id: command.previous_revision.agent_id.clone(),
            revision_number: next_number,
            configuration: command.configuration.clone().into(),
        };
        let revision = agent::AgentRevision {
            reference: reference.into(),
            source: Some(agent::__buffa::oneof::agent_revision::Source::ProposalId(
                command.proposal_id,
            )),
            fork_origin: None,
        };
        let event = AgentRegistryEvent(agent::AgentEvent {
            event: Some(agent::__buffa::oneof::agent_event::Event::AgentRevisionActivated(
                Box::new(agent::AgentRevisionActivated {
                    previous_revision: command.previous_revision.clone().into(),
                    revision: revision.into(),
                }),
            )),
        });
        let expected_previous = command.previous_revision.clone();
        self.commit(
            command.command_id,
            &stream_id,
            event,
            StreamWritePrecondition::StreamExists,
            |state, position| expected_exact_previous(state, position, &expected_previous),
        )
        .await
    }

    /// Records the next revision by reverting to an exact retained revision
    /// after proving that revision's original configuration artifact.
    pub async fn activate_revert(
        &self,
        command: ActivateRevertCommand,
    ) -> Result<AgentRevisionWrite, AgentRevisionWriteError> {
        validate_revision_ref(&command.previous_revision).map_err(map_evolve)?;
        validate_revision_ref(&command.revert_of).map_err(map_evolve)?;
        if command.previous_revision.agent_id != command.revert_of.agent_id {
            return Err(AgentRevisionWriteError::InvalidCommand);
        }
        let stream_id = AgentRevisionStreamId::new(command.previous_revision.agent_id.clone())?;
        let configuration = command
            .revert_of
            .configuration
            .as_option()
            .cloned()
            .ok_or(AgentRevisionWriteError::InvalidCommand)?;
        self.artifacts.lookup(&configuration).await?;

        let next_number = command
            .previous_revision
            .revision_number
            .checked_add(1)
            .ok_or(AgentRevisionWriteError::InvalidCommand)?;
        let reference = agent::AgentRevisionRef {
            agent_id: command.previous_revision.agent_id.clone(),
            revision_number: next_number,
            configuration: configuration.into(),
        };
        let revision = agent::AgentRevision {
            reference: reference.into(),
            source: Some(agent::__buffa::oneof::agent_revision::Source::RevertOfRevision(
                Box::new(command.revert_of),
            )),
            fork_origin: None,
        };
        let event = AgentRegistryEvent(agent::AgentEvent {
            event: Some(agent::__buffa::oneof::agent_event::Event::AgentRevisionActivated(
                Box::new(agent::AgentRevisionActivated {
                    previous_revision: command.previous_revision.clone().into(),
                    revision: revision.into(),
                }),
            )),
        });
        let expected_previous = command.previous_revision.clone();
        self.commit(
            command.command_id,
            &stream_id,
            event,
            StreamWritePrecondition::StreamExists,
            |state, position| expected_exact_previous(state, position, &expected_previous),
        )
        .await
    }

    /// Archives an Active Agent at the exact observed per-Agent stream position.
    /// Does not look up configuration artifacts.
    pub async fn archive(
        &self,
        command: AgentLifecycleCommand,
    ) -> Result<AgentLifecycleWrite, AgentRevisionWriteError> {
        let stream_id = AgentRevisionStreamId::new(command.agent_id.clone())?;
        let event = AgentRegistryEvent(agent::AgentEvent {
            event: Some(agent::__buffa::oneof::agent_event::Event::AgentArchived(Box::new(
                agent::AgentArchived {
                    agent_id: command.agent_id,
                },
            ))),
        });
        self.commit_lifecycle(command.command_id, &stream_id, event, command.expected_position)
            .await
    }

    /// Restores an Archived Agent at the exact observed per-Agent stream
    /// position. Does not look up configuration artifacts.
    pub async fn unarchive(
        &self,
        command: AgentLifecycleCommand,
    ) -> Result<AgentLifecycleWrite, AgentRevisionWriteError> {
        let stream_id = AgentRevisionStreamId::new(command.agent_id.clone())?;
        let event = AgentRegistryEvent(agent::AgentEvent {
            event: Some(agent::__buffa::oneof::agent_event::Event::AgentUnarchived(Box::new(
                agent::AgentUnarchived {
                    agent_id: command.agent_id,
                },
            ))),
        });
        self.commit_lifecycle(command.command_id, &stream_id, event, command.expected_position)
            .await
    }

    async fn commit(
        &self,
        command_id: CommandId,
        stream_id: &AgentRevisionStreamId,
        event: AgentRegistryEvent,
        required_existence: StreamWritePrecondition,
        check_head: impl Fn(
            &AgentRegistryState,
            Option<StreamPosition>,
        ) -> Result<StreamWritePrecondition, AgentRevisionWriteError>,
    ) -> Result<AgentRevisionWrite, AgentRevisionWriteError> {
        self.commit_checked(
            command_id,
            stream_id,
            event,
            required_existence,
            check_head,
            |replayed, committed, outcome| {
                Ok(AgentRevisionWrite {
                    outcome,
                    revision: revision_recorded_by(stream_id, &replayed.state, committed)?,
                    stream_position: committed.stream_position,
                })
            },
        )
        .await
    }

    async fn commit_lifecycle(
        &self,
        command_id: CommandId,
        stream_id: &AgentRevisionStreamId,
        event: AgentRegistryEvent,
        expected_position: StreamPosition,
    ) -> Result<AgentLifecycleWrite, AgentRevisionWriteError> {
        self.commit_checked(
            command_id,
            stream_id,
            event,
            StreamWritePrecondition::StreamExists,
            |_, current| {
                if current != Some(expected_position) {
                    return Err(AgentRevisionWriteError::StaleRevision);
                }
                Ok(StreamWritePrecondition::At(expected_position))
            },
            |replayed, committed, outcome| {
                // Lifecycle payloads carry only the Agent ID. The previous
                // event on this subject proves the original precondition,
                // even when other Agents interleave in the same stream.
                let matches = replayed.events.windows(2).any(|pair| {
                    pair[1].stream_position == committed.stream_position && pair[0].stream_position == expected_position
                });
                if !matches {
                    return Err(AgentRevisionWriteError::Conflict);
                }
                Ok(AgentLifecycleWrite {
                    outcome,
                    stream_position: committed.stream_position,
                })
            },
        )
        .await
    }

    async fn commit_checked<T>(
        &self,
        command_id: CommandId,
        stream_id: &AgentRevisionStreamId,
        event: AgentRegistryEvent,
        required_existence: StreamWritePrecondition,
        check_head: impl Fn(
            &AgentRegistryState,
            Option<StreamPosition>,
        ) -> Result<StreamWritePrecondition, AgentRevisionWriteError>,
        finish: impl FnOnce(
            &super::ReplayedAgentRegistry,
            &StreamEvent,
            AgentRevisionWriteOutcome,
        ) -> Result<T, AgentRevisionWriteError>,
    ) -> Result<T, AgentRevisionWriteError> {
        // JetStream deduplicates across the stream. Scope the delivery ID
        // to the same Agent whose history resolves retries after that window.
        let command_id = CommandId::derive(&command_id.as_uuid(), stream_id.as_str().as_bytes());
        let envelope = encode_command_event(command_id, &event)?;
        let replayed = replay_registry(&self.history, stream_id, self.max_events).await?;
        if let Some(existing) = find_committed_event(&replayed.events, &envelope)? {
            return finish(&replayed, existing, AgentRevisionWriteOutcome::AlreadyApplied);
        }

        match required_existence {
            StreamWritePrecondition::NoStream if replayed.current_position.is_some() => {
                return Err(AgentRevisionWriteError::AlreadyProvisioned);
            }
            StreamWritePrecondition::StreamExists if replayed.current_position.is_none() => {
                return Err(AgentRevisionWriteError::Read(AgentRevisionReadError::MissingHistory));
            }
            _ => {}
        }

        // Cap before the append so a successful publish cannot leave history
        // that this writer (and reader) can no longer replay completely.
        if replayed.events.len() as u64 >= self.max_events {
            return Err(AgentRevisionWriteError::Read(AgentRevisionReadError::TooManyEvents));
        }

        let total_bytes = replayed.events.iter().fold(envelope.content.len(), |size, event| {
            size.saturating_add(event.event.content.len())
        });
        if total_bytes > MAX_AGENT_HISTORY_BYTES {
            return Err(AgentRevisionReadError::HistoryTooLarge.into());
        }
        let precondition = check_head(&replayed.state, replayed.current_position)?;
        let decided = replayed.state.clone().evolve(&event).map_err(map_decide)?;
        decided.validate().map_err(map_evolve)?;
        let attempt = self.append_guarded(stream_id, precondition, &envelope).await;
        if let Err(AppendAttemptError::History(error)) = attempt {
            return Err(error.into());
        }
        let confirmed = replay_registry(&self.history, stream_id, self.max_events).await?;
        let Some(committed) = find_committed_event(&confirmed.events, &envelope)? else {
            return Err(match attempt {
                Err(AppendAttemptError::Stale) => AgentRevisionWriteError::StaleRevision,
                _ => AgentRevisionWriteError::Unacknowledged,
            });
        };
        let outcome = match attempt {
            Ok(position) if position != committed.stream_position => return Err(AgentRevisionWriteError::Conflict),
            Ok(_) => AgentRevisionWriteOutcome::Applied,
            Err(_) => AgentRevisionWriteOutcome::AlreadyApplied,
        };
        finish(&confirmed, committed, outcome)
    }

    async fn append_guarded(
        &self,
        stream_id: &AgentRevisionStreamId,
        precondition: StreamWritePrecondition,
        envelope: &Event,
    ) -> Result<StreamPosition, AppendAttemptError> {
        self.history
            .require_current_profile()
            .await
            .map_err(AppendAttemptError::History)?;
        let subject = StreamSubject::new(self.history.config().subject_for(stream_id))
            .map_err(AgentRevisionHistoryError::from)
            .map_err(AppendAttemptError::History)?;
        let expected_last_subject_sequence = match precondition {
            StreamWritePrecondition::Any | StreamWritePrecondition::StreamExists => {
                return Err(AppendAttemptError::Stale);
            }
            StreamWritePrecondition::NoStream => Some(0),
            StreamWritePrecondition::At(position) => Some(position.as_u64()),
        };
        match append_stream(
            &self.js,
            subject,
            expected_last_subject_sequence,
            std::slice::from_ref(envelope),
        )
        .await
        {
            Ok(position) => Ok(position),
            Err(StreamStoreError::WrongExpectedVersion) => Err(AppendAttemptError::Stale),
            Err(StreamStoreError::Publish(_)) | Err(StreamStoreError::Read(_)) => {
                Err(AppendAttemptError::DuplicateOrUncertain)
            }
        }
    }
}

#[derive(Debug)]
enum AppendAttemptError {
    Stale,
    DuplicateOrUncertain,
    History(AgentRevisionHistoryError),
}

fn expected_empty(
    state: &AgentRegistryState,
    position: Option<StreamPosition>,
) -> Result<StreamWritePrecondition, AgentRevisionWriteError> {
    if position.is_some() || !state.is_missing() {
        return Err(AgentRevisionWriteError::AlreadyProvisioned);
    }
    Ok(StreamWritePrecondition::NoStream)
}

fn expected_exact_previous(
    state: &AgentRegistryState,
    position: Option<StreamPosition>,
    expected_previous: &agent::AgentRevisionRef,
) -> Result<StreamWritePrecondition, AgentRevisionWriteError> {
    let position = position.ok_or(AgentRevisionWriteError::Read(AgentRevisionReadError::MissingHistory))?;
    let agent = state
        .present()
        .ok_or(AgentRevisionWriteError::Read(AgentRevisionReadError::MissingHistory))?;
    let lifecycle = agent
        .lifecycle
        .as_known()
        .filter(|lifecycle| *lifecycle != agent::AgentLifecycle::Unspecified)
        .ok_or(AgentRevisionWriteError::LifecycleConflict)?;
    if lifecycle != agent::AgentLifecycle::Active {
        return Err(AgentRevisionWriteError::LifecycleConflict);
    }
    let latest_number = agent.revisions.keys().copied().max().unwrap_or(0);
    let latest = agent
        .revisions
        .get(&latest_number)
        .and_then(|revision| revision.reference.as_option())
        .ok_or(AgentRevisionWriteError::StaleRevision)?;
    if latest != expected_previous {
        return Err(AgentRevisionWriteError::StaleRevision);
    }
    Ok(StreamWritePrecondition::At(position))
}

fn encode_command_event(command_id: CommandId, event: &AgentRegistryEvent) -> Result<Event, AgentRevisionWriteError> {
    let r#type = event
        .event_type()
        .map_err(|error| AgentRevisionWriteError::Encode(error.to_string()))?
        .to_owned();
    let content = event
        .encode()
        .map_err(|error| AgentRevisionWriteError::Encode(error.to_string()))?;
    if content.len() > MAX_AGENT_EVENT_BYTES {
        return Err(AgentRevisionWriteError::Encode("event exceeds bounded size".into()));
    }
    Ok(Event {
        id: command_id.event_id(0),
        r#type,
        content,
        headers: Headers::empty(),
    })
}

/// Locates an exact prior append. Same command id with different bytes is a
/// hard conflict, including after later revisions and after JetStream dedup
/// would otherwise allow reuse.
fn find_committed_event<'a>(
    events: &'a [StreamEvent],
    envelope: &Event,
) -> Result<Option<&'a StreamEvent>, AgentRevisionWriteError> {
    let mut exact = None;
    for event in events {
        if event.event.id != envelope.id {
            continue;
        }
        if event.event.r#type == envelope.r#type && event.event.content == envelope.content {
            if exact.is_some() {
                return Err(AgentRevisionWriteError::Conflict);
            }
            exact = Some(event);
            continue;
        }
        return Err(AgentRevisionWriteError::Conflict);
    }
    Ok(exact)
}

fn revision_recorded_by(
    stream_id: &AgentRevisionStreamId,
    state: &AgentRegistryState,
    committed: &StreamEvent,
) -> Result<AgentRevisionRead, AgentRevisionWriteError> {
    let agent = state
        .present()
        .ok_or(AgentRevisionWriteError::Read(AgentRevisionReadError::MissingHistory))?;
    if agent.agent_id != stream_id.as_str() {
        return Err(AgentRevisionWriteError::Read(
            AgentRevisionReadError::StreamIdentityMismatch,
        ));
    }
    let lifecycle = agent
        .lifecycle
        .as_known()
        .filter(|lifecycle| *lifecycle != agent::AgentLifecycle::Unspecified)
        .ok_or_else(|| AgentRevisionWriteError::Evolve("unknown Agent lifecycle".into()))?;
    let decoded = committed
        .decode::<AgentRegistryEvent>()
        .map_err(|error| AgentRevisionWriteError::Read(AgentRevisionReadError::Decode(error.to_string())))?;
    let EventDecodeOutcome::Decoded(decoded) = decoded else {
        return Err(AgentRevisionWriteError::Read(AgentRevisionReadError::UnknownEvent(
            committed.event.r#type.clone(),
        )));
    };
    let revision_number = match decoded.0.event.as_ref() {
        Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioned(event)) => event.revision,
        Some(agent::__buffa::oneof::agent_event::Event::AgentRevisionActivated(event)) => event
            .revision
            .as_option()
            .and_then(|revision| revision.reference.as_option())
            .map(|reference| reference.revision_number)
            .ok_or(AgentRevisionWriteError::Conflict)?,
        _ => return Err(AgentRevisionWriteError::Conflict),
    };
    let revision = agent
        .revisions
        .get(&revision_number)
        .cloned()
        .ok_or(AgentRevisionWriteError::Read(AgentRevisionReadError::RevisionNotFound))?;
    let reference = revision
        .reference
        .as_option()
        .cloned()
        .ok_or(AgentRevisionWriteError::Read(AgentRevisionReadError::RevisionNotFound))?;
    let configuration = reference
        .configuration
        .as_option()
        .cloned()
        .ok_or(AgentRevisionWriteError::Read(AgentRevisionReadError::RevisionNotFound))?;
    Ok(AgentRevisionRead::from_parts(
        reference,
        revision,
        configuration,
        lifecycle,
    ))
}

fn map_evolve(error: AgentRevisionEvolveError) -> AgentRevisionWriteError {
    match error {
        AgentRevisionEvolveError::AlreadyProvisioned => AgentRevisionWriteError::AlreadyProvisioned,
        AgentRevisionEvolveError::LifecycleConflict | AgentRevisionEvolveError::UnknownLifecycle => {
            AgentRevisionWriteError::LifecycleConflict
        }
        AgentRevisionEvolveError::ProposalAlreadyActivated
        | AgentRevisionEvolveError::RevertMismatch
        | AgentRevisionEvolveError::InvalidForkOrigin => AgentRevisionWriteError::Conflict,
        AgentRevisionEvolveError::InvalidRevision
        | AgentRevisionEvolveError::InvalidConfigurationReference
        | AgentRevisionEvolveError::InvalidProvisioningId
        | AgentRevisionEvolveError::MissingEvent
        | AgentRevisionEvolveError::MissingField(_)
        | AgentRevisionEvolveError::IdentityMismatch
        | AgentRevisionEvolveError::MissingGenesis => AgentRevisionWriteError::InvalidCommand,
    }
}

fn map_decide(error: AgentRevisionEvolveError) -> AgentRevisionWriteError {
    match error {
        AgentRevisionEvolveError::AlreadyProvisioned => AgentRevisionWriteError::AlreadyProvisioned,
        AgentRevisionEvolveError::InvalidRevision => AgentRevisionWriteError::StaleRevision,
        AgentRevisionEvolveError::ProposalAlreadyActivated => AgentRevisionWriteError::Conflict,
        other => map_evolve(other),
    }
}
