// Protected write lifecycle for `policy.connection_permissions`.
//
// The policy plane owns ConnectionPermission writes. This checkout has no
// policy-service package, so the Connector control service hosts the bounded
// writer beside its existing fail-closed reader. No broker or grant path is a
// writer here.
//
// Command identity is scoped to the exact subject history before it becomes a
// Decider event id. Recovery re-decides the recorded predecessor, so reusing a
// command id with different intent is a conflict rather than an idempotent
// success. Set and Clear also honor the no-event success cases from the wire
// contract, but only after their expected revision has been proved current.

use std::collections::BTreeSet;
use std::convert::Infallible;

use async_nats::jetstream::{self, kv};
use buffa::MessageField;
use trogon_decider::{
    Active, Decider, Decision, DecisionError, Evolve, Terminal, WritePrecondition, evaluate_decision,
};
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ProtectedHistoryError};
use trogon_decider_runtime::{
    CommandError, CommandExecution, CommandId, EventData, EventDecode, EventEncode, EventIdentity, EventPayloadError,
    EventType, ReadFrom, ReadStreamRequest, StoreError, StreamEvent, StreamPosition, StreamRead as _,
};
use trogon_identity_types::{PrincipalId as IdentityPrincipalId, SubjectPrincipalId};
use trogonai_proto::connections::types::v1alpha1::{self as types, ConnectionUseMode};
use trogonai_proto::policy::connection_permissions::v1alpha1 as v1;
use trogonai_proto::policy::subjects::v1alpha1::{PolicySubject, policy_subject};
use trogonai_proto::projects::projects::v1alpha1::ProjectId;

use super::admin::AdminContext;
use super::connection_control::ConnectionAuthority;
use super::connection_permissions::{
    ConnectionPermissionEvent, ConnectionPermissionEvolveError, ConnectionPermissionInputError,
    ConnectionPermissionReadError, ConnectionPermissionReader, ConnectionPermissionState, ConnectionPermissionStreamId,
    ConnectionPermissionSubjectError, ConnectionPermissionSubjects, require_parent_subject, require_policy,
    require_provisioning_id,
};

type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// The live answer from an authority port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorityDecision {
    Authorized,
    Denied,
}

/// Typed subject facts returned by the authoritative bind port.
#[derive(Clone, Debug, PartialEq)]
pub struct PolicySubjectBinding {
    pub subject: PolicySubject,
    pub decision: AuthorityDecision,
}

/// Whether a command adds or widens authority, or removes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerAdministrationOperation {
    Grant,
    Revoke,
}

/// Writer-owned event wrapper. The protected reader exposes the wire event and
/// its codec, while command execution additionally requires `EventIdentity`.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionPermissionWriteEvent(pub ConnectionPermissionEvent);

/// Writer-owned fold wrapper so the existing reader state stays untouched.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConnectionPermissionWriteState(ConnectionPermissionState);

impl Terminal for ConnectionPermissionWriteState {
    type Outcome = Infallible;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        None
    }
}

impl Evolve<ConnectionPermissionWriteEvent> for ConnectionPermissionWriteState {
    type Error = ConnectionPermissionEvolveError;

    fn evolve(self, event: &ConnectionPermissionWriteEvent) -> Result<Self, Self::Error> {
        self.0.evolve(&event.0).map(Self)
    }
}

impl EventIdentity for ConnectionPermissionWriteEvent {}

impl EventType for ConnectionPermissionWriteEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        self.0.event_type()
    }
}

impl EventEncode for ConnectionPermissionWriteEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.0.encode()
    }
}

impl EventDecode for ConnectionPermissionWriteEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        Ok(ConnectionPermissionEvent::decode(event)?.map(Self))
    }
}

/// Proves the subject exists and the actor may bind policy to that exact
/// subject. This is the ADR 0071 subject-bind authority, not a policy lookup.
#[async_trait::async_trait]
pub trait PolicySubjectBindingAuthority: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    async fn authorize_bind(
        &self,
        actor: &AdminContext,
        subject: &PolicySubject,
    ) -> Result<PolicySubjectBinding, Self::Error>;
}

/// Authoritative owner-side facts for one exact Connection.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionOwnerFacts {
    pub connection_id: types::ConnectionId,
    pub authority: ConnectionAuthority,
}

/// Reads the authoritative Connection owner. The returned codec is the same
/// `ConnectionAuthority` used by the control plane, including its logical owner
/// and immutable custody parent.
#[async_trait::async_trait]
pub trait ConnectionOwnerReader: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    async fn load_owner(
        &self,
        connection_id: &types::ConnectionId,
    ) -> Result<Option<ConnectionOwnerFacts>, Self::Error>;
}

/// Authorizes an actor on the logical owner's side of an exact Connection.
#[async_trait::async_trait]
pub trait ConnectionOwnerAdministration: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    async fn authorize_owner(
        &self,
        actor: &AdminContext,
        authority: &ConnectionAuthority,
        operation: OwnerAdministrationOperation,
    ) -> Result<AuthorityDecision, Self::Error>;
}

/// Authorizes a `ConnectionsUnder` target. Implementations must authorize only
/// the non-person-owned scope represented by that target. They must never treat
/// it as authority over a person-owned Connection; personal delegations use
/// `ConnectionOwnerAdministration` on an exact ConnectionId instead.
#[async_trait::async_trait]
pub trait ConnectionScopeAdministration: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    async fn authorize_scope(
        &self,
        actor: &AdminContext,
        project_id: &ProjectId,
        operation: OwnerAdministrationOperation,
    ) -> Result<AuthorityDecision, Self::Error>;
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionPermissionCommandError {
    #[error("connection-permission command is missing its subject")]
    MissingSubject,
    #[error("connection-permission provisioning_id is only valid for an Agent subject")]
    ProvisioningIdRequiresAgent,
    #[error(transparent)]
    InvalidSubject(#[from] ConnectionPermissionSubjectError),
    #[error("connection-permission history is already initialized")]
    AlreadyInitialized,
    #[error("connection-permission history is not initialized")]
    NotInitialized,
    #[error("connection-permission command names another subject")]
    SubjectMismatch,
    #[error(transparent)]
    Invalid(#[from] ConnectionPermissionInputError),
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionPermissionWriteError {
    #[error("connection-permission history is not protected: {0}")]
    UnprotectedHistory(#[from] ProtectedHistoryError),
    #[error(transparent)]
    Reader(#[from] ConnectionPermissionReadError),
    #[error(transparent)]
    Command(#[from] ConnectionPermissionCommandError),
    #[error(transparent)]
    Subject(#[from] ConnectionPermissionSubjectError),
    #[error("policy subject binding was denied")]
    PolicySubjectBindDenied,
    #[error("policy subject binding facts name another subject")]
    PolicySubjectBindMismatch,
    #[error("policy subject binding authority is unavailable: {0}")]
    PolicySubjectBindUnavailable(#[source] BoxError),
    #[error("connection owner facts are unavailable: {0}")]
    ConnectionOwnerUnavailable(#[source] BoxError),
    #[error("connection permit target was not found")]
    ConnectionOwnerNotFound,
    #[error("connection owner facts name another connection")]
    ConnectionOwnerIdentityMismatch,
    #[error("connection owner authority is inconsistent with its custody parent")]
    ConnectionOwnerMismatch,
    #[error("owner-side administration was denied")]
    OwnerAdministrationDenied,
    #[error("owner-side administration is unavailable: {0}")]
    OwnerAdministrationUnavailable(#[source] BoxError),
    #[error("custody-scope administration was denied")]
    ScopeAdministrationDenied,
    #[error("custody-scope administration is unavailable: {0}")]
    ScopeAdministrationUnavailable(#[source] BoxError),
    #[error("personal delegation requires a specific Agent, Files or LLM Gateway subject")]
    PersonalDelegationRequiresAgent,
    #[error("personal delegation cannot be installed by Initialize")]
    PersonalDelegationNotInstallable,
    #[error("personal delegation requires the owning person's own act")]
    PersonalDelegationRequiresOwner,
    #[error("personal delegation cannot issue provider tokens")]
    PersonalDelegationTokenIssuance,
    #[error("connection-permission command has no policy")]
    MissingPolicy,
    #[error("connection-permission command has a malformed permit target")]
    MalformedPermitTarget,
    #[error("connection-permission command id was already recorded with different intent")]
    CommandConflict,
    #[error("connection-permission expected revision must be positive")]
    ExpectedRevisionRequired,
    #[error("connection-permission history changed from the expected revision")]
    RevisionConflict,
    #[error("connection-permission history is already initialized")]
    AlreadyInitialized,
    #[error("connection-permission decision did not produce exactly one event")]
    NoDecidedEvent,
    #[error("failed to read connection-permission history: {0}")]
    Read(#[source] BoxError),
    #[error("failed to decode connection-permission history: {0}")]
    Decode(#[source] BoxError),
    #[error("connection-permission history contains an unknown event")]
    UnknownEvent,
    #[error("decided connection-permission event is invalid: {0}")]
    Evolve(#[source] ConnectionPermissionEvolveError),
    #[error("connection-permission history replay failed: {0}")]
    Replay(#[source] ConnectionPermissionEvolveError),
    #[error("failed to append connection-permission history: {0}")]
    Append(#[source] BoxError),
}

#[derive(Clone, Debug, PartialEq)]
pub struct InitializeConnectionPermissionCommand {
    command: v1::InitializeConnectionPermission,
    subject: PolicySubject,
    stream_id: ConnectionPermissionStreamId,
}

impl InitializeConnectionPermissionCommand {
    pub fn subject(&self) -> &PolicySubject {
        &self.subject
    }

    pub fn policy(&self) -> Result<&v1::ConnectionPermissionPolicy, ConnectionPermissionWriteError> {
        self.command
            .policy
            .as_option()
            .ok_or(ConnectionPermissionWriteError::MissingPolicy)
    }
}

impl TryFrom<v1::InitializeConnectionPermission> for InitializeConnectionPermissionCommand {
    type Error = ConnectionPermissionCommandError;

    fn try_from(command: v1::InitializeConnectionPermission) -> Result<Self, Self::Error> {
        let subject = command
            .subject
            .as_option()
            .cloned()
            .ok_or(ConnectionPermissionCommandError::MissingSubject)?;
        let stream_id = ConnectionPermissionStreamId::from_subject(&subject)?;
        Ok(Self {
            command,
            subject,
            stream_id,
        })
    }
}

impl Decider for InitializeConnectionPermissionCommand {
    type StreamId = ConnectionPermissionStreamId;
    type State = ConnectionPermissionWriteState;
    type Event = ConnectionPermissionWriteEvent;
    type DecideError = ConnectionPermissionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.0.initialized().is_some() {
            return Err(ConnectionPermissionCommandError::AlreadyInitialized);
        }
        if command.command.provisioning_id.is_some()
            && !matches!(command.subject.subject, Some(policy_subject::Subject::AgentId(_)))
        {
            return Err(ConnectionPermissionCommandError::ProvisioningIdRequiresAgent);
        }
        require_parent_subject(command.command.resource_parent.as_option(), &command.subject)?;
        require_policy(&command.subject, &command.command.policy)?;
        require_provisioning_id(&command.command.provisioning_id)?;
        let event = ConnectionPermissionWriteEvent(ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
            event: Some(v1::connection_permission_event::Event::ConnectionPermissionInitialized(
                Box::new(v1::ConnectionPermissionInitialized {
                    subject: MessageField::some(command.subject.clone()),
                    policy: command.command.policy.clone(),
                    provisioning_id: command.command.provisioning_id.clone(),
                    resource_parent: command.command.resource_parent.clone(),
                }),
            )),
        }));
        Ok(Decision::event(event))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SetConnectionPermissionCommand {
    command: v1::SetConnectionPermission,
    subject: PolicySubject,
    stream_id: ConnectionPermissionStreamId,
}

impl SetConnectionPermissionCommand {
    pub fn subject(&self) -> &PolicySubject {
        &self.subject
    }

    pub fn policy(&self) -> Result<&v1::ConnectionPermissionPolicy, ConnectionPermissionWriteError> {
        self.command
            .policy
            .as_option()
            .ok_or(ConnectionPermissionWriteError::MissingPolicy)
    }
}

impl TryFrom<v1::SetConnectionPermission> for SetConnectionPermissionCommand {
    type Error = ConnectionPermissionCommandError;

    fn try_from(command: v1::SetConnectionPermission) -> Result<Self, Self::Error> {
        let subject = command
            .subject
            .as_option()
            .cloned()
            .ok_or(ConnectionPermissionCommandError::MissingSubject)?;
        let stream_id = ConnectionPermissionStreamId::from_subject(&subject)?;
        Ok(Self {
            command,
            subject,
            stream_id,
        })
    }
}

impl Decider for SetConnectionPermissionCommand {
    type StreamId = ConnectionPermissionStreamId;
    type State = ConnectionPermissionWriteState;
    type Event = ConnectionPermissionWriteEvent;
    type DecideError = ConnectionPermissionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.require_subject(&command.subject, command.command.resource_parent.as_option())?;
        require_policy(&command.subject, &command.command.policy)?;
        let event = ConnectionPermissionWriteEvent(ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
            event: Some(v1::connection_permission_event::Event::ConnectionPermissionSet(
                Box::new(v1::ConnectionPermissionSet {
                    subject: MessageField::some(command.subject.clone()),
                    policy: command.command.policy.clone(),
                    resource_parent: command.command.resource_parent.clone(),
                }),
            )),
        }));
        Ok(Decision::event(event))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClearConnectionPermissionCommand {
    command: v1::ClearConnectionPermission,
    subject: PolicySubject,
    stream_id: ConnectionPermissionStreamId,
}

impl ClearConnectionPermissionCommand {
    pub fn subject(&self) -> &PolicySubject {
        &self.subject
    }
}

impl TryFrom<v1::ClearConnectionPermission> for ClearConnectionPermissionCommand {
    type Error = ConnectionPermissionCommandError;

    fn try_from(command: v1::ClearConnectionPermission) -> Result<Self, Self::Error> {
        let subject = command
            .subject
            .as_option()
            .cloned()
            .ok_or(ConnectionPermissionCommandError::MissingSubject)?;
        let stream_id = ConnectionPermissionStreamId::from_subject(&subject)?;
        Ok(Self {
            command,
            subject,
            stream_id,
        })
    }
}

impl Decider for ClearConnectionPermissionCommand {
    type StreamId = ConnectionPermissionStreamId;
    type State = ConnectionPermissionWriteState;
    type Event = ConnectionPermissionWriteEvent;
    type DecideError = ConnectionPermissionCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        state.require_subject(&command.subject, command.command.resource_parent.as_option())?;
        let event = ConnectionPermissionWriteEvent(ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
            event: Some(v1::connection_permission_event::Event::ConnectionPermissionCleared(
                Box::new(v1::ConnectionPermissionCleared {
                    subject: MessageField::some(command.subject.clone()),
                    resource_parent: command.command.resource_parent.clone(),
                }),
            )),
        }));
        Ok(Decision::event(event))
    }
}

impl ConnectionPermissionWriteState {
    fn require_subject(
        &self,
        subject: &PolicySubject,
        parent: Option<&v1::ConnectionPermissionParent>,
    ) -> Result<(), ConnectionPermissionCommandError> {
        let current = self
            .0
            .initialized()
            .ok_or(ConnectionPermissionCommandError::NotInitialized)?;
        let parent = require_parent_subject(parent, subject)?;
        if current.subject.as_option() != Some(subject) || current.resource_parent.as_option() != Some(parent) {
            return Err(ConnectionPermissionCommandError::SubjectMismatch);
        }
        Ok(())
    }
}

/// The four authoritative ports the writer needs. Grouping them keeps the
/// constructor explicit without hiding any authority behind a permissive
/// default.
pub struct ConnectionPermissionAuthorities<B, R, O, S> {
    pub subject_binding: B,
    pub connection_owners: R,
    pub owner_administration: O,
    pub scope_administration: S,
}

impl<B, R, O, S> ConnectionPermissionAuthorities<B, R, O, S> {
    pub fn new(subject_binding: B, connection_owners: R, owner_administration: O, scope_administration: S) -> Self {
        Self {
            subject_binding,
            connection_owners,
            owner_administration,
            scope_administration,
        }
    }
}

/// Service-owned writer for one protected ConnectionPermission event stream.
pub struct ConnectionPermissionWriter<B, R, O, S> {
    reader: ConnectionPermissionReader,
    store: JetStreamStore<ConnectionPermissionSubjects>,
    subject_authority: B,
    connection_owners: R,
    owner_administration: O,
    scope_administration: S,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Initialize,
    DirectOwner,
    Update,
}

impl<B, R, O, S> ConnectionPermissionWriter<B, R, O, S>
where
    B: PolicySubjectBindingAuthority,
    R: ConnectionOwnerReader,
    O: ConnectionOwnerAdministration,
    S: ConnectionScopeAdministration,
{
    pub fn new(
        js: jetstream::Context,
        events_stream: jetstream::stream::Stream,
        snapshots: kv::Store,
        prefix: impl Into<String>,
        authorities: ConnectionPermissionAuthorities<B, R, O, S>,
    ) -> Result<Self, ConnectionPermissionWriteError> {
        let prefix = prefix.into();
        let reader =
            ConnectionPermissionReader::new(js.clone(), events_stream.clone(), snapshots.clone(), prefix.clone())?;
        let resolver = ConnectionPermissionSubjects::new(prefix)?;
        let store = JetStreamStore::builder(js, events_stream, snapshots).with_subject_resolver(resolver);
        Ok(Self {
            reader,
            store,
            subject_authority: authorities.subject_binding,
            connection_owners: authorities.connection_owners,
            owner_administration: authorities.owner_administration,
            scope_administration: authorities.scope_administration,
        })
    }

    pub async fn initialize(
        &self,
        actor: &AdminContext,
        command_id: CommandId,
        command: v1::InitializeConnectionPermission,
    ) -> Result<u64, ConnectionPermissionWriteError> {
        self.create(actor, command_id, command, Change::Initialize).await
    }

    /// Direct owner action for an already registered agent without a permission
    /// history. Provisioning must still go through initialize and cannot install
    /// a personal delegation. NoStream makes concurrent first grants exclusive.
    pub async fn delegate_personal_http(
        &self,
        actor: &AdminContext,
        command_id: CommandId,
        command: v1::SetConnectionPermission,
    ) -> Result<u64, ConnectionPermissionWriteError> {
        let [permit] = command.policy.permitted.as_slice() else {
            return Err(ConnectionPermissionWriteError::MalformedPermitTarget);
        };
        let rules = &permit.ceiling.http_requests.rules;
        if !matches!(command.subject.subject, Some(policy_subject::Subject::AgentId(_)))
            || !matches!(permit_target(permit)?, PermitTarget::Connection(_))
            || permit.modes.len() != 1
            || permit.modes[0].as_known() != Some(ConnectionUseMode::HttpProxy)
            || !permit.ceiling.scopes.is_empty()
            || !permit.ceiling.mcp_tools.is_empty()
            || rules.is_empty()
            || rules.iter().any(|rule| {
                rule.host != rules[0].host
                    || rule.host.host.is_empty()
                    || rule.host.port != 443
                    || rule.host.host.contains('*')
                    || rule.methods.is_empty()
                    || rule
                        .methods
                        .iter()
                        .any(|m| matches!(m.as_known(), None | Some(types::HttpMethod::Unspecified)))
                    || !rule.path_prefix.starts_with('/')
                    || rule.path_prefix.contains(['?', '#', '\\', '%'])
                    || rule.path_prefix[1..]
                        .split('/')
                        .any(|part| matches!(part, "" | "." | ".."))
            })
        {
            return Err(ConnectionPermissionWriteError::PersonalDelegationNotInstallable);
        }
        let direct_id = CommandId::derive(&command_id.as_uuid(), b"delegate-personal-http");
        self.create(
            actor,
            direct_id,
            v1::InitializeConnectionPermission {
                subject: command.subject,
                policy: command.policy,
                resource_parent: command.resource_parent,
                provisioning_id: None,
            },
            Change::DirectOwner,
        )
        .await
    }

    async fn create(
        &self,
        actor: &AdminContext,
        command_id: CommandId,
        command: v1::InitializeConnectionPermission,
        origin: Change,
    ) -> Result<u64, ConnectionPermissionWriteError> {
        let command = InitializeConnectionPermissionCommand::try_from(command)?;
        let subject = command.subject().clone();
        let stream_id = ConnectionPermissionStreamId::from_subject(&subject)?;
        self.authorize_subject(actor, &subject).await?;
        if origin == Change::Initialize
            && let Some(revision) = self.recover_command(&stream_id, command_id, &command, None).await?
        {
            return Ok(revision);
        }
        decide_event(ConnectionPermissionWriteState::default(), &command)?;
        self.authorize_policy_changes(actor, &subject, None, Some(command.policy()?), origin)
            .await?;
        if origin == Change::DirectOwner
            && let Some(revision) = self.recover_command(&stream_id, command_id, &command, None).await?
        {
            return Ok(revision);
        }
        let scoped_command_id = self.scoped_command_id(command_id, &stream_id);
        match CommandExecution::new(&self.store, &command)
            .with_command_id(scoped_command_id)
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position().as_u64()),
            Err(error) => {
                if let Some(revision) = self.recover_command(&stream_id, command_id, &command, None).await? {
                    return Ok(revision);
                }
                Err(match error {
                    CommandError::Decision(DecisionError::Rejected(error)) => {
                        ConnectionPermissionWriteError::Command(error)
                    }
                    CommandError::Decision(DecisionError::Evolve(error)) => {
                        ConnectionPermissionWriteError::Evolve(error)
                    }
                    CommandError::Replay(trogon_decider_runtime::ReplayError::Evolve(error)) => {
                        ConnectionPermissionWriteError::Replay(error)
                    }
                    CommandError::Store(StoreError::Append(JetStreamStoreError::OptimisticConcurrencyConflict(_))) => {
                        ConnectionPermissionWriteError::AlreadyInitialized
                    }
                    other => ConnectionPermissionWriteError::Append(Box::new(other)),
                })
            }
        }
    }

    pub async fn set(
        &self,
        actor: &AdminContext,
        command_id: CommandId,
        expected_revision: u64,
        command: v1::SetConnectionPermission,
    ) -> Result<u64, ConnectionPermissionWriteError> {
        let expected = expected_position(expected_revision)?;
        let command = SetConnectionPermissionCommand::try_from(command)?;
        let subject = command.subject().clone();
        let stream_id = ConnectionPermissionStreamId::from_subject(&subject)?;
        self.authorize_subject(actor, &subject).await?;
        if let Some(revision) = self
            .recover_command(&stream_id, command_id, &command, Some(expected_revision))
            .await?
        {
            return Ok(revision);
        }
        let (state, revision) = self.reader.load_state(&subject).await?;
        decide_event(ConnectionPermissionWriteState(state.clone()), &command)?;
        let previous_policy = state.initialized().and_then(|current| current.policy.as_option());
        let next_policy = command.policy()?;
        self.authorize_policy_changes(actor, &subject, previous_policy, Some(next_policy), Change::Update)
            .await?;
        if revision != expected_revision {
            return Err(ConnectionPermissionWriteError::RevisionConflict);
        }
        if previous_policy.is_some_and(|previous| policies_equivalent(previous, next_policy)) {
            return Ok(expected_revision);
        }

        match CommandExecution::new(&self.store, &command)
            .with_command_id(self.scoped_command_id(command_id, &stream_id))
            .with_expected_revision(Some(expected))
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position().as_u64()),
            Err(error) => {
                if let Some(revision) = self
                    .recover_command(&stream_id, command_id, &command, Some(expected_revision))
                    .await?
                {
                    return Ok(revision);
                }
                Err(match error {
                    CommandError::Decision(DecisionError::Rejected(error)) => {
                        ConnectionPermissionWriteError::Command(error)
                    }
                    CommandError::Decision(DecisionError::Evolve(error)) => {
                        ConnectionPermissionWriteError::Evolve(error)
                    }
                    CommandError::Replay(trogon_decider_runtime::ReplayError::Evolve(error)) => {
                        ConnectionPermissionWriteError::Replay(error)
                    }
                    CommandError::Store(StoreError::Append(JetStreamStoreError::OptimisticConcurrencyConflict(_))) => {
                        ConnectionPermissionWriteError::RevisionConflict
                    }
                    other => ConnectionPermissionWriteError::Append(Box::new(other)),
                })
            }
        }
    }

    pub async fn clear(
        &self,
        actor: &AdminContext,
        command_id: CommandId,
        expected_revision: u64,
        command: v1::ClearConnectionPermission,
    ) -> Result<u64, ConnectionPermissionWriteError> {
        let expected = expected_position(expected_revision)?;
        let command = ClearConnectionPermissionCommand::try_from(command)?;
        let subject = command.subject().clone();
        let stream_id = ConnectionPermissionStreamId::from_subject(&subject)?;
        self.authorize_subject(actor, &subject).await?;
        if let Some(revision) = self
            .recover_command(&stream_id, command_id, &command, Some(expected_revision))
            .await?
        {
            return Ok(revision);
        }
        let (state, revision) = self.reader.load_state(&subject).await?;
        decide_event(ConnectionPermissionWriteState(state.clone()), &command)?;
        let previous_policy = state.initialized().and_then(|current| current.policy.as_option());
        self.authorize_policy_changes(actor, &subject, previous_policy, None, Change::Update)
            .await?;
        if revision != expected_revision {
            return Err(ConnectionPermissionWriteError::RevisionConflict);
        }
        if previous_policy.is_none() {
            return Ok(expected_revision);
        }

        match CommandExecution::new(&self.store, &command)
            .with_command_id(self.scoped_command_id(command_id, &stream_id))
            .with_expected_revision(Some(expected))
            .execute()
            .await
        {
            Ok(result) => Ok(result.stream_position().as_u64()),
            Err(error) => {
                if let Some(revision) = self
                    .recover_command(&stream_id, command_id, &command, Some(expected_revision))
                    .await?
                {
                    return Ok(revision);
                }
                Err(match error {
                    CommandError::Decision(DecisionError::Rejected(error)) => {
                        ConnectionPermissionWriteError::Command(error)
                    }
                    CommandError::Decision(DecisionError::Evolve(error)) => {
                        ConnectionPermissionWriteError::Evolve(error)
                    }
                    CommandError::Replay(trogon_decider_runtime::ReplayError::Evolve(error)) => {
                        ConnectionPermissionWriteError::Replay(error)
                    }
                    CommandError::Store(StoreError::Append(JetStreamStoreError::OptimisticConcurrencyConflict(_))) => {
                        ConnectionPermissionWriteError::RevisionConflict
                    }
                    other => ConnectionPermissionWriteError::Append(Box::new(other)),
                })
            }
        }
    }

    async fn authorize_subject(
        &self,
        actor: &AdminContext,
        subject: &PolicySubject,
    ) -> Result<(), ConnectionPermissionWriteError> {
        let binding = self
            .subject_authority
            .authorize_bind(actor, subject)
            .await
            .map_err(|error| ConnectionPermissionWriteError::PolicySubjectBindUnavailable(Box::new(error)))?;
        if binding.subject != *subject {
            return Err(ConnectionPermissionWriteError::PolicySubjectBindMismatch);
        }
        match binding.decision {
            AuthorityDecision::Authorized => Ok(()),
            AuthorityDecision::Denied => Err(ConnectionPermissionWriteError::PolicySubjectBindDenied),
        }
    }

    async fn authorize_policy_changes(
        &self,
        actor: &AdminContext,
        subject: &PolicySubject,
        previous: Option<&v1::ConnectionPermissionPolicy>,
        next: Option<&v1::ConnectionPermissionPolicy>,
        change: Change,
    ) -> Result<(), ConnectionPermissionWriteError> {
        for target in changed_targets(previous, next)? {
            let operation = if next.is_some_and(|policy| policy_has_target(policy, &target)) {
                OwnerAdministrationOperation::Grant
            } else {
                OwnerAdministrationOperation::Revoke
            };
            let permit = next
                .and_then(|policy| permit_for_target(policy, &target))
                .or_else(|| previous.and_then(|policy| permit_for_target(policy, &target)))
                .ok_or(ConnectionPermissionWriteError::MalformedPermitTarget)?;
            self.authorize_target(actor, subject, permit, operation, change).await?;
        }
        Ok(())
    }

    async fn authorize_target(
        &self,
        actor: &AdminContext,
        subject: &PolicySubject,
        permit: &v1::ConnectionPermit,
        operation: OwnerAdministrationOperation,
        change: Change,
    ) -> Result<(), ConnectionPermissionWriteError> {
        match permit_target(permit)? {
            PermitTarget::Connection(connection_id) => {
                let connection_id = types::ConnectionId { value: connection_id };
                let facts = self
                    .connection_owners
                    .load_owner(&connection_id)
                    .await
                    .map_err(|error| ConnectionPermissionWriteError::ConnectionOwnerUnavailable(Box::new(error)))?
                    .ok_or(ConnectionPermissionWriteError::ConnectionOwnerNotFound)?;
                if facts.connection_id != connection_id {
                    return Err(ConnectionPermissionWriteError::ConnectionOwnerIdentityMismatch);
                }
                self.validate_owner(actor, subject, permit, &facts.authority, operation, change)?;
                match self
                    .owner_administration
                    .authorize_owner(actor, &facts.authority, operation)
                    .await
                    .map_err(|error| ConnectionPermissionWriteError::OwnerAdministrationUnavailable(Box::new(error)))?
                {
                    AuthorityDecision::Authorized => Ok(()),
                    AuthorityDecision::Denied => Err(ConnectionPermissionWriteError::OwnerAdministrationDenied),
                }
            }
            PermitTarget::Under(project_id) => {
                let project_id = ProjectId { value: project_id };
                match self
                    .scope_administration
                    .authorize_scope(actor, &project_id, operation)
                    .await
                    .map_err(|error| ConnectionPermissionWriteError::ScopeAdministrationUnavailable(Box::new(error)))?
                {
                    AuthorityDecision::Authorized => Ok(()),
                    AuthorityDecision::Denied => Err(ConnectionPermissionWriteError::ScopeAdministrationDenied),
                }
            }
        }
    }

    fn validate_owner(
        &self,
        actor: &AdminContext,
        subject: &PolicySubject,
        permit: &v1::ConnectionPermit,
        authority: &ConnectionAuthority,
        operation: OwnerAdministrationOperation,
        change: Change,
    ) -> Result<(), ConnectionPermissionWriteError> {
        let gateway = matches!(
            subject.subject,
            Some(policy_subject::Subject::Workload(role))
                if role.as_known().and_then(crate::connection_permissions::workload_purpose) == Some(v1::WorkloadPurpose::ModelInference)
        );
        if (gateway || change == Change::DirectOwner)
            && !matches!(authority.owner.owner, Some(types::connection_owner::Owner::Person(_)))
        {
            return Err(ConnectionPermissionWriteError::ConnectionOwnerMismatch);
        }
        match authority.owner.owner.as_ref() {
            Some(types::connection_owner::Owner::Project(project)) => {
                if project.project_id.as_option().is_none_or(|id| id.value.is_empty())
                    || project.project_id.as_option() != authority.resource_parent.project_id.as_option()
                {
                    return Err(ConnectionPermissionWriteError::ConnectionOwnerMismatch);
                }
            }
            Some(types::connection_owner::Owner::Workspace(workspace)) => {
                if workspace.workspace.as_option().is_none_or(|id| id.value.is_empty()) {
                    return Err(ConnectionPermissionWriteError::ConnectionOwnerMismatch);
                }
            }
            Some(types::connection_owner::Owner::Person(person)) => {
                if person.principal_id.as_option().is_none_or(|id| id.value.is_empty()) {
                    return Err(ConnectionPermissionWriteError::ConnectionOwnerMismatch);
                }
                // A direct owner action may create the first inference permit.
                // The Decider rejects provisioning IDs for every workload subject.
                if change == Change::Initialize && !gateway {
                    return Err(ConnectionPermissionWriteError::PersonalDelegationNotInstallable);
                }
                if operation == OwnerAdministrationOperation::Grant {
                    let permitted_workload = matches!(
                        subject.subject,
                        Some(policy_subject::Subject::Workload(role))
                            if role.as_known().and_then(crate::connection_permissions::workload_purpose).is_some()
                    );
                    if !matches!(subject.subject, Some(policy_subject::Subject::AgentId(_))) && !permitted_workload {
                        return Err(ConnectionPermissionWriteError::PersonalDelegationRequiresAgent);
                    }
                    if permit
                        .modes
                        .iter()
                        .any(|mode| mode.as_known() == Some(ConnectionUseMode::TokenIssuance))
                    {
                        return Err(ConnectionPermissionWriteError::PersonalDelegationTokenIssuance);
                    }
                    if !actor_is_person(actor, person) {
                        return Err(ConnectionPermissionWriteError::PersonalDelegationRequiresOwner);
                    }
                }
            }
            None => return Err(ConnectionPermissionWriteError::ConnectionOwnerMismatch),
        }
        Ok(())
    }

    fn scoped_command_id(&self, command_id: CommandId, stream_id: &ConnectionPermissionStreamId) -> CommandId {
        CommandId::derive(&command_id.as_uuid(), stream_id.to_string().as_bytes())
    }

    async fn recover_command<C>(
        &self,
        stream_id: &ConnectionPermissionStreamId,
        command_id: CommandId,
        command: &C,
        expected_revision: Option<u64>,
    ) -> Result<Option<u64>, ConnectionPermissionWriteError>
    where
        C: Decider<
                StreamId = ConnectionPermissionStreamId,
                State = ConnectionPermissionWriteState,
                Event = ConnectionPermissionWriteEvent,
                DecideError = ConnectionPermissionCommandError,
            > + Sync,
    {
        let response = self
            .store
            .read_stream(ReadStreamRequest {
                stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| ConnectionPermissionWriteError::Read(Box::new(error)))?;
        let event_id = self.scoped_command_id(command_id, stream_id).event_id(0);
        let Some((index, recorded)) = response
            .events
            .iter()
            .enumerate()
            .find(|(_, event)| event.event.id == event_id)
        else {
            return Ok(None);
        };
        let preceding = &response.events[..index];
        if preceding.last().map(|event| event.stream_position.as_u64()) != expected_revision {
            return Err(ConnectionPermissionWriteError::CommandConflict);
        }
        let before = replay(preceding)?;
        let expected = decide_event(before, command).map_err(|_| ConnectionPermissionWriteError::CommandConflict)?;
        let event_type = expected
            .event_type()
            .map_err(|error| ConnectionPermissionWriteError::Decode(Box::new(error)))?;
        let content = expected
            .encode()
            .map_err(|error| ConnectionPermissionWriteError::Decode(Box::new(error)))?;
        if recorded.event.r#type != event_type || recorded.event.content != content {
            return Err(ConnectionPermissionWriteError::CommandConflict);
        }
        Ok(Some(recorded.stream_position.as_u64()))
    }
}

fn expected_position(expected_revision: u64) -> Result<StreamPosition, ConnectionPermissionWriteError> {
    if expected_revision == 0 {
        return Err(ConnectionPermissionWriteError::ExpectedRevisionRequired);
    }
    StreamPosition::try_new(expected_revision).map_err(|error| ConnectionPermissionWriteError::Append(Box::new(error)))
}

fn actor_is_person(actor: &AdminContext, person: &types::PersonOwner) -> bool {
    let Some(principal_id) = person.principal_id.as_option() else {
        return false;
    };
    let Ok(principal_id) = IdentityPrincipalId::new(&principal_id.value) else {
        return false;
    };
    SubjectPrincipalId::from(&principal_id).as_str() == actor.principal
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PermitTarget {
    Connection(String),
    Under(String),
}

fn permit_target(permit: &v1::ConnectionPermit) -> Result<PermitTarget, ConnectionPermissionWriteError> {
    let target = permit
        .target
        .as_option()
        .and_then(|target| target.target.as_ref())
        .ok_or(ConnectionPermissionWriteError::MalformedPermitTarget)?;
    match target {
        v1::connection_target::Target::ConnectionId(connection_id) if !connection_id.value.is_empty() => {
            Ok(PermitTarget::Connection(connection_id.value.clone()))
        }
        v1::connection_target::Target::Under(under)
            if under
                .project_id
                .as_option()
                .is_some_and(|project| !project.value.is_empty()) =>
        {
            Ok(PermitTarget::Under(
                under
                    .project_id
                    .as_option()
                    .map(|project| project.value.clone())
                    .ok_or(ConnectionPermissionWriteError::MalformedPermitTarget)?,
            ))
        }
        _ => Err(ConnectionPermissionWriteError::MalformedPermitTarget),
    }
}

fn policy_has_target(policy: &v1::ConnectionPermissionPolicy, target: &PermitTarget) -> bool {
    policy
        .permitted
        .iter()
        .filter_map(|permit| permit_target(permit).ok())
        .any(|candidate| &candidate == target)
}

fn permit_for_target<'a>(
    policy: &'a v1::ConnectionPermissionPolicy,
    target: &PermitTarget,
) -> Option<&'a v1::ConnectionPermit> {
    policy
        .permitted
        .iter()
        .find(|permit| permit_target(permit).is_ok_and(|candidate| &candidate == target))
}

fn permits_equivalent(left: &[&v1::ConnectionPermit], right: &[&v1::ConnectionPermit]) -> bool {
    let mut unmatched = right.to_vec();
    for permit in left {
        let Some(index) = unmatched.iter().position(|candidate| *candidate == *permit) else {
            return false;
        };
        unmatched.remove(index);
    }
    unmatched.is_empty()
}

fn policies_equivalent(left: &v1::ConnectionPermissionPolicy, right: &v1::ConnectionPermissionPolicy) -> bool {
    let left: Vec<_> = left.permitted.iter().collect();
    let right: Vec<_> = right.permitted.iter().collect();
    permits_equivalent(&left, &right)
}

fn changed_targets<'a>(
    previous: Option<&'a v1::ConnectionPermissionPolicy>,
    next: Option<&'a v1::ConnectionPermissionPolicy>,
) -> Result<Vec<PermitTarget>, ConnectionPermissionWriteError> {
    let mut targets = BTreeSet::new();
    if let Some(previous) = previous {
        for permit in &previous.permitted {
            targets.insert(permit_target(permit)?);
        }
    }
    if let Some(next) = next {
        for permit in &next.permitted {
            targets.insert(permit_target(permit)?);
        }
    }
    let mut changed = Vec::new();
    for target in targets {
        let previous_permits: Vec<_> = previous
            .map(|policy| {
                policy
                    .permitted
                    .iter()
                    .filter(|permit| permit_target(permit).is_ok_and(|candidate| candidate == target))
                    .collect()
            })
            .unwrap_or_default();
        let next_permits: Vec<_> = next
            .map(|policy| {
                policy
                    .permitted
                    .iter()
                    .filter(|permit| permit_target(permit).is_ok_and(|candidate| candidate == target))
                    .collect()
            })
            .unwrap_or_default();
        if !permits_equivalent(&previous_permits, &next_permits) {
            changed.push(target);
        }
    }
    Ok(changed)
}

fn decide_event<C>(
    state: ConnectionPermissionWriteState,
    command: &C,
) -> Result<ConnectionPermissionWriteEvent, ConnectionPermissionWriteError>
where
    C: Decider<
            State = ConnectionPermissionWriteState,
            Event = ConnectionPermissionWriteEvent,
            DecideError = ConnectionPermissionCommandError,
        >,
{
    let (_, events) = evaluate_decision(state, command).map_err(|error| match error {
        DecisionError::Terminal(outcome) => match outcome {},
        DecisionError::Rejected(error) => ConnectionPermissionWriteError::Command(error),
        DecisionError::Evolve(error) => ConnectionPermissionWriteError::Evolve(error),
    })?;
    let [event]: [_; 1] = events
        .into_vec()
        .try_into()
        .map_err(|_| ConnectionPermissionWriteError::NoDecidedEvent)?;
    Ok(event)
}

fn replay(events: &[StreamEvent]) -> Result<ConnectionPermissionWriteState, ConnectionPermissionWriteError> {
    let mut state = ConnectionPermissionWriteState::default();
    for event in events {
        let decoded = event
            .decode::<ConnectionPermissionWriteEvent>()
            .map_err(|error| ConnectionPermissionWriteError::Decode(Box::new(error)))?;
        let Some(event) = decoded else {
            return Err(ConnectionPermissionWriteError::UnknownEvent);
        };
        state = state.evolve(&event).map_err(ConnectionPermissionWriteError::Replay)?;
    }
    Ok(state)
}
