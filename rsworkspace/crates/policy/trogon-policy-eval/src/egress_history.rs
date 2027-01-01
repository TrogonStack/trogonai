//! Decisions and replay for one policy subject's egress permission.

use std::collections::BTreeSet;

use buffa::{Message as _, MessageField, MessageName as _};
use trogon_decider_runtime::{
    Active, AdmissionError, AppendFailure, CommandError, CommandExecution, CommandId, Decider, Decision, DecisionError,
    EventData, EventDecode, EventEncode, EventIdentity, EventPayloadError, EventType, Evolve, ReadFrom,
    ReadStreamRequest, StoreError, StreamAppend, StreamPosition, StreamRead, Terminal, TerminalCheck,
    WritePrecondition,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{
    ClearEgressPermission, EgressPermissionCleared, EgressPermissionInitialized, EgressPermissionPolicy,
    EgressPermissionSet, InitializeEgressPermission, SetEgressPermission,
};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicySubject;

use crate::{EgressDestination, Subject};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EgressPermissionState {
    genesis: Option<EgressPermissionInitialized>,
    policy: Option<EgressPermissionPolicy>,
}

impl EgressPermissionState {
    pub fn genesis(&self) -> Option<&EgressPermissionInitialized> {
        self.genesis.as_ref()
    }

    pub fn policy(&self) -> Option<&EgressPermissionPolicy> {
        self.policy.as_ref()
    }

    fn require_subject(&self, subject: &PolicySubject) -> Result<(), EgressPermissionError> {
        let genesis = self.genesis().ok_or(EgressPermissionError::NotInitialized)?;
        if genesis.subject.as_option() != Some(subject) {
            return Err(EgressPermissionError::SubjectMismatch);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum EgressPermissionError {
    #[error("the egress permission subject is invalid")]
    InvalidSubject,
    #[error("the egress permission has an empty, invalid, or repeated destination")]
    InvalidPolicy,
    #[error("a provisioning ID must be nonblank and name an Agent's provisioning operation")]
    InvalidProvisioning,
    #[error("the egress permission already has a genesis event")]
    AlreadyInitialized,
    #[error("the egress permission has no genesis event")]
    NotInitialized,
    #[error("the egress permission names a different subject")]
    SubjectMismatch,
    /// The dispatch layer can acknowledge this decision after revision validation.
    #[error("the egress permission is unchanged")]
    Unchanged,
}

#[derive(Debug, thiserror::Error)]
pub enum EgressPermissionDispatchError {
    #[error(transparent)]
    Decide(#[from] EgressPermissionError),
    #[error("the egress permission changed since the supplied revision")]
    RevisionConflict,
    #[error("the egress permission command could not be persisted")]
    Execution(#[source] Box<dyn std::error::Error + Send + Sync>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum EgressPermissionEvent {
    Initialized(EgressPermissionInitialized),
    Set(EgressPermissionSet),
    Cleared(EgressPermissionCleared),
}

type WireError = EventPayloadError<buffa::DecodeError>;

impl EventIdentity for EgressPermissionEvent {}

impl EventType for EgressPermissionEvent {
    type Error = WireError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Initialized(_) => EgressPermissionInitialized::FULL_NAME,
            Self::Set(_) => EgressPermissionSet::FULL_NAME,
            Self::Cleared(_) => EgressPermissionCleared::FULL_NAME,
        })
    }
}

impl EventEncode for EgressPermissionEvent {
    type Error = WireError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(match self {
            Self::Initialized(event) => event.encode_to_vec(),
            Self::Set(event) => event.encode_to_vec(),
            Self::Cleared(event) => event.encode_to_vec(),
        })
    }
}

impl EventDecode for EgressPermissionEvent {
    type Error = WireError;

    fn decode(data: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        match data.event_type {
            EgressPermissionInitialized::FULL_NAME => {
                EgressPermissionInitialized::decode_from_slice(data.payload).map(Self::Initialized)
            }
            EgressPermissionSet::FULL_NAME => EgressPermissionSet::decode_from_slice(data.payload).map(Self::Set),
            EgressPermissionCleared::FULL_NAME => {
                EgressPermissionCleared::decode_from_slice(data.payload).map(Self::Cleared)
            }
            other => return Err(EventPayloadError::unknown_event_type(other)),
        }
        .map(Some)
        .map_err(EventPayloadError::Decode)
    }
}

impl Terminal for EgressPermissionState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

impl Evolve<EgressPermissionEvent> for EgressPermissionState {
    type Error = EgressPermissionError;

    fn evolve(self, event: &EgressPermissionEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event {
            EgressPermissionEvent::Initialized(event) => {
                if state.genesis.is_some() {
                    return Err(EgressPermissionError::AlreadyInitialized);
                }
                let subject = parse_subject(event.subject.as_option())?;
                require_provisioning_origin(&subject, event.provisioning_id.as_deref())?;
                destinations(event.policy.as_option())?;
                state.genesis = Some(event.clone());
                state.policy = event.policy.as_option().cloned();
            }
            EgressPermissionEvent::Set(event) => {
                state.require_subject(event.subject.as_option().ok_or(EgressPermissionError::InvalidSubject)?)?;
                destinations(event.policy.as_option())?;
                state.policy = event.policy.as_option().cloned();
            }
            EgressPermissionEvent::Cleared(event) => {
                state.require_subject(event.subject.as_option().ok_or(EgressPermissionError::InvalidSubject)?)?;
                if state.policy.take().is_none() {
                    return Err(EgressPermissionError::Unchanged);
                }
            }
        }
        Ok(state)
    }
}

/// Creates the permission under its exact subject identity.
pub struct InitializeEgressHistory {
    subject: Subject,
    command: InitializeEgressPermission,
}

impl InitializeEgressHistory {
    pub fn new(command: InitializeEgressPermission) -> Result<Self, EgressPermissionError> {
        let subject = parse_subject(command.subject.as_option())?;
        require_provisioning_origin(&subject, command.provisioning_id.as_deref())?;
        destinations(command.policy.as_option())?;
        Ok(Self { subject, command })
    }

    /// Applies an already authorized initialization with a stable command ID.
    pub async fn dispatch<S: StreamRead<Subject> + StreamAppend<Subject>>(
        &self,
        store: &S,
        command_id: CommandId,
    ) -> Result<StreamPosition, EgressPermissionDispatchError> {
        match CommandExecution::new(store, self)
            .with_command_id(command_id)
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position),
            Err(CommandError::Decision(DecisionError::Rejected(error))) => Err(error.into()),
            Err(error) => Err(EgressPermissionDispatchError::Execution(Box::new(error))),
        }
    }
}

impl Decider for InitializeEgressHistory {
    type StreamId = Subject;
    type State = EgressPermissionState;
    type Event = EgressPermissionEvent;
    type DecideError = EgressPermissionError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Subject {
        &self.subject
    }

    fn decide(state: Active<EgressPermissionState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.genesis().is_some() {
            return Err(EgressPermissionError::AlreadyInitialized);
        }
        Ok(Decision::event(EgressPermissionEvent::Initialized(
            EgressPermissionInitialized {
                subject: command.command.subject.clone(),
                policy: command.command.policy.clone(),
                provisioning_id: command.command.provisioning_id.clone(),
            },
        )))
    }
}

/// Replaces or clears the permission while retaining its genesis receipt.
/// Dispatch supplies the original expected stream revision to CommandExecution.
pub struct ChangeEgressHistory {
    subject: Subject,
    subject_wire: PolicySubject,
    policy: Option<EgressPermissionPolicy>,
}

impl ChangeEgressHistory {
    pub fn replace(command: SetEgressPermission) -> Result<Self, EgressPermissionError> {
        let subject_wire = command
            .subject
            .into_option()
            .ok_or(EgressPermissionError::InvalidSubject)?;
        let subject = parse_subject(Some(&subject_wire))?;
        destinations(command.policy.as_option())?;
        Ok(Self {
            subject,
            subject_wire,
            policy: command.policy.into_option(),
        })
    }

    pub fn clear(command: ClearEgressPermission) -> Result<Self, EgressPermissionError> {
        let subject_wire = command
            .subject
            .into_option()
            .ok_or(EgressPermissionError::InvalidSubject)?;
        let subject = parse_subject(Some(&subject_wire))?;
        Ok(Self {
            subject,
            subject_wire,
            policy: None,
        })
    }

    /// Applies an already authorized change at the original positive revision.
    pub async fn dispatch<S: StreamRead<Subject> + StreamAppend<Subject>>(
        &self,
        store: &S,
        command_id: CommandId,
        expected_revision: StreamPosition,
    ) -> Result<StreamPosition, EgressPermissionDispatchError> {
        match CommandExecution::new(store, self)
            .with_command_id(command_id)
            .with_expected_revision(expected_revision)
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position),
            Err(CommandError::Decision(DecisionError::Rejected(EgressPermissionError::Unchanged))) => {
                // An unchanged decision has no append on which to enforce the original revision.
                let read = store
                    .read_stream_bounded(
                        ReadStreamRequest {
                            stream_id: self.stream_id(),
                            from: ReadFrom::Position(expected_revision),
                        },
                        1,
                    )
                    .await
                    .map_err(|error| EgressPermissionDispatchError::Execution(Box::new(error)))?;
                if read.current_position == Some(expected_revision) {
                    Ok(expected_revision)
                } else {
                    Err(EgressPermissionDispatchError::RevisionConflict)
                }
            }
            Err(CommandError::Decision(DecisionError::Rejected(error))) => Err(error.into()),
            Err(CommandError::Admission(AdmissionError::PreconditionConflict(_))) => {
                Err(EgressPermissionDispatchError::RevisionConflict)
            }
            Err(CommandError::Store(StoreError::Append(ref error)))
                if store.classify_append_failure(error) == AppendFailure::WriteConflict =>
            {
                Err(EgressPermissionDispatchError::RevisionConflict)
            }
            Err(error) => Err(EgressPermissionDispatchError::Execution(Box::new(error))),
        }
    }
}

impl Decider for ChangeEgressHistory {
    type StreamId = Subject;
    type State = EgressPermissionState;
    type Event = EgressPermissionEvent;
    type DecideError = EgressPermissionError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Subject {
        &self.subject
    }

    fn decide(state: Active<EgressPermissionState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.require_subject(&command.subject_wire)?;
        let event = match command.policy.as_ref() {
            Some(policy) => {
                if let Some(current) = state.policy()
                    && same_destinations(current, policy)
                {
                    return Err(EgressPermissionError::Unchanged);
                }
                EgressPermissionEvent::Set(EgressPermissionSet {
                    subject: MessageField::some(command.subject_wire.clone()),
                    policy: MessageField::some(policy.clone()),
                })
            }
            None => {
                if state.policy().is_none() {
                    return Err(EgressPermissionError::Unchanged);
                }
                EgressPermissionEvent::Cleared(EgressPermissionCleared {
                    subject: MessageField::some(command.subject_wire.clone()),
                })
            }
        };
        Ok(Decision::event(event))
    }
}

fn parse_subject(subject: Option<&PolicySubject>) -> Result<Subject, EgressPermissionError> {
    Subject::try_from(subject.ok_or(EgressPermissionError::InvalidSubject)?)
        .map_err(|_| EgressPermissionError::InvalidSubject)
}

fn require_provisioning_origin(subject: &Subject, origin: Option<&str>) -> Result<(), EgressPermissionError> {
    if origin.is_some_and(|value| value.trim().is_empty() || !matches!(subject, Subject::Agent(_))) {
        return Err(EgressPermissionError::InvalidProvisioning);
    }
    Ok(())
}

// Both policies have unique, exact hosts and ports from construction or replay.
fn same_destinations(current: &EgressPermissionPolicy, requested: &EgressPermissionPolicy) -> bool {
    use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::__buffa::oneof::egress_destination::Destination;

    fn keys(policy: &EgressPermissionPolicy) -> impl Iterator<Item = (&str, u32)> {
        policy
            .permitted
            .iter()
            .filter_map(|destination| match destination.destination.as_ref()? {
                Destination::Host(host) => Some((host.host.as_str(), host.port)),
            })
    }

    if current.permitted.len() != requested.permitted.len() {
        return false;
    }
    let existing = keys(current).collect::<BTreeSet<_>>();
    keys(requested).all(|key| existing.contains(&key))
}

fn destinations(policy: Option<&EgressPermissionPolicy>) -> Result<BTreeSet<EgressDestination>, EgressPermissionError> {
    let policy = policy.ok_or(EgressPermissionError::InvalidPolicy)?;
    let destinations = policy
        .permitted
        .iter()
        .map(EgressDestination::try_from)
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(|_| EgressPermissionError::InvalidPolicy)?;
    if destinations.is_empty() || destinations.len() != policy.permitted.len() {
        return Err(EgressPermissionError::InvalidPolicy);
    }
    Ok(destinations)
}

#[cfg(test)]
mod tests;
