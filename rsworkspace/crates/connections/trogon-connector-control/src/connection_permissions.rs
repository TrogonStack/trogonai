//! Fail-closed reads of `policy.connection_permissions` histories.
//!
//! [ADR 0093 Decision 5](../../../../../docs/adr/0093-connection-ownership-and-delegation.md)
//! makes `policy/connection_permissions` a policy-plane module. This tree has
//! no policy-service write owner, so this module is deliberately a bounded
//! reader only: it folds the pinned event contract and exposes the live policy
//! for a `PolicyRuleRef`. It never initializes, sets, clears, or infers a
//! permit, and it is not evidence that policy-plane authority exists.

mod constants;
use std::fmt;

use async_nats::jetstream::{self, kv};
use buffa::{Message as _, MessageField, MessageName as _};
use trogon_decider::{EventData, EventDecode, EventEncode, EventPayloadError, EventType, Evolve};
use trogon_decider_nats::{
    JetStreamStore, ProtectedHistoryError, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope,
    SubjectScopeError, SubjectState, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionUseMode;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject,
};
use trogonai_policy_proto::connection_permissions::state::v1alpha1 as state_v1;
use trogonai_policy_proto::connection_permissions::v1alpha1 as v1;

#[cfg(test)]
mod tests;

pub use self::constants::DEFAULT_MAX_PERMISSION_EVENTS;

#[derive(Debug, thiserror::Error)]
pub enum ConnectionPermissionSubjectError {
    #[error("invalid connection-permission stream subject: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("invalid connection-permission subject scope: {0}")]
    Scope(#[from] SubjectScopeError),
    #[error("connection-permission subject is missing its identity")]
    MissingSubject,
    #[error("connection-permission subject identity is empty")]
    EmptySubject,
    #[error("failed to read connection-permission subject position: {0}")]
    Position(#[from] StreamStoreError),
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionPermissionReadError {
    #[error("policy rule reference is not a connection-permission rule")]
    WrongRuleKind,
    #[error("policy rule reference is missing its subject")]
    MissingSubject,
    #[error("connection-permission stream does not preserve protected history: {0}")]
    UnprotectedHistory(#[from] ProtectedHistoryError),
    #[error("connection-permission stream does not contain subject scope '{0}'")]
    EventSubjectScope(String),
    #[error(transparent)]
    Subject(#[from] ConnectionPermissionSubjectError),
    #[error("failed to read connection-permission history: {0}")]
    Read(String),
    #[error("failed to decode connection-permission event: {0}")]
    Decode(String),
    #[error("invalid connection-permission history: {0}")]
    Evolve(String),
    #[error("connection-permission event type '{0}' is not owned by this stream")]
    UnknownEvent(String),
    #[error("connection-permission history exceeds the bounded read limit")]
    TooManyEvents,
    #[error("connection-permission history belongs to a different subject")]
    StreamIdentityMismatch,
    #[error("connection-permission revision {requested} is not present; observed {observed}")]
    RevisionUnavailable { requested: u64, observed: u64 },
    #[error("connection-permission history was absent at the referenced revision but now exists at {observed}")]
    HistoryAppeared { observed: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionPermissionEvolveError {
    #[error("connection-permission stream already has a genesis event")]
    AlreadyInitialized,
    #[error("connection-permission stream has no genesis event")]
    MissingGenesis,
    #[error("connection-permission event is missing its payload")]
    MissingEvent,
    #[error("connection-permission event subject does not match the stream")]
    SubjectMismatch,
    #[error(transparent)]
    Invalid(#[from] ConnectionPermissionInputError),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionPermissionInputError {
    #[error("connection permission is missing required field '{0}'")]
    MissingField(&'static str),
    #[error("connection-permission parent does not name its subject")]
    ParentMismatch,
    #[error("connection-permission policy must contain at least one permit")]
    EmptyPolicy,
    #[error("connection-permission policy contains an invalid permit")]
    InvalidPermit,
    #[error("connection-permission provisioning_id must not be blank")]
    BlankProvisioningId,
}

/// The explicit no-history state of one connection-permission history.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionPermissionState(state_v1::State);

impl Default for ConnectionPermissionState {
    fn default() -> Self {
        Self(state_v1::State {
            state: Some(state_v1::state::State::Missing(Box::default())),
        })
    }
}

impl ConnectionPermissionState {
    pub fn initialized(&self) -> Option<&state_v1::InitializedConnectionPermission> {
        match self.0.state.as_ref() {
            Some(state_v1::state::State::Initialized(initialized)) => Some(initialized),
            _ => None,
        }
    }

    pub fn is_missing(&self) -> bool {
        self.initialized().is_none()
    }
}

/// One connection-permission event envelope payload.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionPermissionEvent(pub v1::ConnectionPermissionEvent);

/// Stable stream identity derived from a `PolicySubject`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionPermissionStreamId {
    kind: &'static str,
    id: String,
}

impl ConnectionPermissionStreamId {
    pub fn from_subject(subject: &PolicySubject) -> Result<Self, ConnectionPermissionSubjectError> {
        match subject.subject.as_ref() {
            Some(policy_subject::Subject::AgentId(agent)) if !agent.value.is_empty() => Ok(Self {
                kind: "agent",
                id: hex::encode(agent.value.as_bytes()),
            }),
            Some(policy_subject::Subject::Node(node)) if !node.value.is_empty() => Ok(Self {
                kind: "node",
                id: hex::encode(node.value.as_bytes()),
            }),
            Some(policy_subject::Subject::Workload(role)) => {
                let role = role
                    .as_known()
                    .filter(|role| workload_purpose(*role).is_some())
                    .ok_or(ConnectionPermissionSubjectError::EmptySubject)?;
                Ok(Self {
                    kind: "workload",
                    id: hex::encode((role as i32).to_be_bytes()),
                })
            }
            Some(_) => Err(ConnectionPermissionSubjectError::EmptySubject),
            None => Err(ConnectionPermissionSubjectError::MissingSubject),
        }
    }
}

impl fmt::Display for ConnectionPermissionStreamId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}", self.kind, self.id)
    }
}

/// Resolves one policy-subject history inside a declared scope.
#[derive(Clone)]
pub struct ConnectionPermissionSubjects {
    prefix: String,
    scope: SubjectScope,
}

impl ConnectionPermissionSubjects {
    pub fn new(prefix: impl Into<String>) -> Result<Self, ConnectionPermissionSubjectError> {
        let prefix = prefix.into();
        let scope = SubjectScope::new(prefix.as_str())?;
        Ok(Self { prefix, scope })
    }
}

impl StreamSubjectResolver<ConnectionPermissionStreamId> for ConnectionPermissionSubjects {
    type Error = ConnectionPermissionSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &ConnectionPermissionStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("{}.{}", self.prefix, stream_id))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

pub(super) fn require_parent_subject<'a>(
    parent: Option<&'a v1::ConnectionPermissionParent>,
    subject: &PolicySubject,
) -> Result<&'a v1::ConnectionPermissionParent, ConnectionPermissionInputError> {
    let parent = parent.ok_or(ConnectionPermissionInputError::MissingField("resource_parent"))?;
    if parent.subject.as_option() != Some(subject) {
        return Err(ConnectionPermissionInputError::ParentMismatch);
    }
    Ok(parent)
}

pub(crate) fn workload_purpose(role: WorkloadRole) -> Option<v1::WorkloadPurpose> {
    match role {
        WorkloadRole::Files => Some(v1::WorkloadPurpose::FileImport),
        WorkloadRole::LlmGateway => Some(v1::WorkloadPurpose::ModelInference),
        _ => None,
    }
}

pub(super) fn require_policy<'a>(
    subject: &PolicySubject,
    policy: &'a MessageField<v1::ConnectionPermissionPolicy, buffa::Inline<v1::ConnectionPermissionPolicy>>,
) -> Result<&'a v1::ConnectionPermissionPolicy, ConnectionPermissionInputError> {
    let policy = policy
        .as_option()
        .ok_or(ConnectionPermissionInputError::MissingField("policy"))?;
    if policy.permitted.is_empty() {
        return Err(ConnectionPermissionInputError::EmptyPolicy);
    }
    let purpose = match subject.subject.as_ref() {
        Some(policy_subject::Subject::Workload(role)) => Some(
            role.as_known()
                .and_then(workload_purpose)
                .ok_or(ConnectionPermissionInputError::InvalidPermit)?,
        ),
        _ => None,
    };
    for permit in &policy.permitted {
        if permit.workload_purposes.len() != usize::from(purpose.is_some())
            || permit
                .workload_purposes
                .iter()
                .any(|candidate| candidate.as_known() != purpose)
        {
            return Err(ConnectionPermissionInputError::InvalidPermit);
        }
        let target = permit
            .target
            .as_option()
            .and_then(|target| target.target.as_ref())
            .ok_or(ConnectionPermissionInputError::InvalidPermit)?;
        if purpose == Some(v1::WorkloadPurpose::ModelInference)
            && (!matches!(target, v1::connection_target::Target::ConnectionId(_))
                || permit.modes.len() != 1
                || permit.modes[0].as_known() != Some(ConnectionUseMode::HttpProxy)
                || !crate::connection_grants::workload::valid_model_permit_ceiling(permit.ceiling.as_option()))
        {
            return Err(ConnectionPermissionInputError::InvalidPermit);
        }
        match target {
            v1::connection_target::Target::ConnectionId(id) if id.value.is_empty() => {
                return Err(ConnectionPermissionInputError::InvalidPermit);
            }
            v1::connection_target::Target::Under(under)
                if under
                    .project_id
                    .as_option()
                    .is_none_or(|project| project.value.is_empty()) =>
            {
                return Err(ConnectionPermissionInputError::InvalidPermit);
            }
            _ => {}
        }
        if permit.modes.iter().any(|mode| {
            mode.as_known()
                .is_none_or(|mode| mode == ConnectionUseMode::Unspecified)
        }) {
            return Err(ConnectionPermissionInputError::InvalidPermit);
        }
        if let Some(ceiling) = permit.ceiling.as_option()
            && (ceiling
                .connector_id
                .as_option()
                .is_none_or(|connector| connector.value.is_empty())
                || (ceiling.scopes.is_empty()
                    && ceiling.mcp_tools.is_empty()
                    && ceiling.http_requests.as_option().is_none()))
        {
            return Err(ConnectionPermissionInputError::InvalidPermit);
        }
    }
    Ok(policy)
}

pub(super) fn require_provisioning_id(value: &Option<String>) -> Result<(), ConnectionPermissionInputError> {
    if value.as_ref().is_some_and(|id| id.trim().is_empty()) {
        return Err(ConnectionPermissionInputError::BlankProvisioningId);
    }
    Ok(())
}

impl Evolve<ConnectionPermissionEvent> for ConnectionPermissionState {
    type Error = ConnectionPermissionEvolveError;

    fn evolve(self, event: &ConnectionPermissionEvent) -> Result<Self, Self::Error> {
        let event = event
            .0
            .event
            .as_ref()
            .ok_or(ConnectionPermissionEvolveError::MissingEvent)?;
        match event {
            v1::connection_permission_event::Event::ConnectionPermissionInitialized(initialized) => {
                if self.initialized().is_some() {
                    return Err(ConnectionPermissionEvolveError::AlreadyInitialized);
                }
                let subject = initialized
                    .subject
                    .as_option()
                    .ok_or(ConnectionPermissionInputError::MissingField("subject"))?;
                let parent = require_parent_subject(initialized.resource_parent.as_option(), subject)?;
                require_policy(subject, &initialized.policy)?;
                require_provisioning_id(&initialized.provisioning_id)?;
                let state = state_v1::InitializedConnectionPermission {
                    subject: MessageField::some(subject.clone()),
                    policy: initialized.policy.clone(),
                    provisioning_id: initialized.provisioning_id.clone(),
                    resource_parent: MessageField::some(parent.clone()),
                };
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Initialized(Box::new(state))),
                }))
            }
            v1::connection_permission_event::Event::ConnectionPermissionSet(set) => {
                let mut current = self
                    .initialized()
                    .cloned()
                    .ok_or(ConnectionPermissionEvolveError::MissingGenesis)?;
                let subject = set
                    .subject
                    .as_option()
                    .ok_or(ConnectionPermissionInputError::MissingField("subject"))?;
                let parent = require_parent_subject(set.resource_parent.as_option(), subject)?;
                if current.subject.as_option() != Some(subject) || current.resource_parent.as_option() != Some(parent) {
                    return Err(ConnectionPermissionEvolveError::SubjectMismatch);
                }
                current.policy = MessageField::some(require_policy(subject, &set.policy)?.clone());
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Initialized(Box::new(current))),
                }))
            }
            v1::connection_permission_event::Event::ConnectionPermissionCleared(cleared) => {
                let mut current = self
                    .initialized()
                    .cloned()
                    .ok_or(ConnectionPermissionEvolveError::MissingGenesis)?;
                let subject = cleared
                    .subject
                    .as_option()
                    .ok_or(ConnectionPermissionInputError::MissingField("subject"))?;
                let parent = require_parent_subject(cleared.resource_parent.as_option(), subject)?;
                if current.subject.as_option() != Some(subject) || current.resource_parent.as_option() != Some(parent) {
                    return Err(ConnectionPermissionEvolveError::SubjectMismatch);
                }
                current.policy = MessageField::none();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Initialized(Box::new(current))),
                }))
            }
        }
    }
}

impl EventType for ConnectionPermissionEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::connection_permission_event::Event::ConnectionPermissionInitialized(_)) => {
                Ok(v1::ConnectionPermissionInitialized::FULL_NAME)
            }
            Some(v1::connection_permission_event::Event::ConnectionPermissionSet(_)) => {
                Ok(v1::ConnectionPermissionSet::FULL_NAME)
            }
            Some(v1::connection_permission_event::Event::ConnectionPermissionCleared(_)) => {
                Ok(v1::ConnectionPermissionCleared::FULL_NAME)
            }
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventEncode for ConnectionPermissionEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::connection_permission_event::Event::ConnectionPermissionInitialized(event)) => {
                Ok(event.encode_to_vec())
            }
            Some(v1::connection_permission_event::Event::ConnectionPermissionSet(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_permission_event::Event::ConnectionPermissionCleared(event)) => {
                Ok(event.encode_to_vec())
            }
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for ConnectionPermissionEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let decoded = if event.event_type == v1::ConnectionPermissionInitialized::FULL_NAME {
            v1::ConnectionPermissionInitialized::decode_from_slice(event.payload)
                .map(|event| v1::connection_permission_event::Event::ConnectionPermissionInitialized(Box::new(event)))
        } else if event.event_type == v1::ConnectionPermissionSet::FULL_NAME {
            v1::ConnectionPermissionSet::decode_from_slice(event.payload)
                .map(|event| v1::connection_permission_event::Event::ConnectionPermissionSet(Box::new(event)))
        } else if event.event_type == v1::ConnectionPermissionCleared::FULL_NAME {
            v1::ConnectionPermissionCleared::decode_from_slice(event.payload)
                .map(|event| v1::connection_permission_event::Event::ConnectionPermissionCleared(Box::new(event)))
        } else {
            return Ok(None);
        };
        match decoded {
            Ok(event) => Ok(Some(Self(v1::ConnectionPermissionEvent { event: Some(event) }))),
            Err(error) => Err(EventPayloadError::Decode(error)),
        }
    }
}

/// The folded state and current stream revision of one permission history.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionPermissionRead {
    pub subject: PolicySubject,
    pub state: state_v1::State,
    pub stream_revision: u64,
}

impl ConnectionPermissionRead {
    pub fn initialized(&self) -> Option<&state_v1::InitializedConnectionPermission> {
        match self.state.state.as_ref() {
            Some(state_v1::state::State::Initialized(initialized)) => Some(initialized),
            _ => None,
        }
    }

    pub fn policy(&self) -> Option<&v1::ConnectionPermissionPolicy> {
        self.initialized()?.policy.as_option()
    }

    pub fn permits(&self) -> &[v1::ConnectionPermit] {
        self.policy().map_or(&[], |policy| policy.permitted.as_slice())
    }

    pub fn policy_ref(&self) -> PolicyRuleRef {
        PolicyRuleRef {
            kind: PolicyRuleKind::ConnectionPermission.into(),
            subject: MessageField::some(self.subject.clone()),
            stream_revision: self.stream_revision,
        }
    }
}

/// Reads connection-permission histories from one protected JetStream stream.
#[derive(Clone)]
pub struct ConnectionPermissionReader {
    js: jetstream::Context,
    events_stream: jetstream::stream::Stream,
    snapshots: kv::Store,
    prefix: String,
    max_events: u64,
}

impl ConnectionPermissionReader {
    pub fn new(
        js: jetstream::Context,
        events_stream: jetstream::stream::Stream,
        snapshots: kv::Store,
        prefix: impl Into<String>,
    ) -> Result<Self, ConnectionPermissionReadError> {
        let prefix = prefix.into();
        let scope = SubjectScope::new(prefix.as_str()).map_err(ConnectionPermissionSubjectError::from)?;
        let config = &events_stream.cached_info().config;
        require_protected_history(config)?;
        if !config.subjects.contains(&scope.pattern()) {
            return Err(ConnectionPermissionReadError::EventSubjectScope(scope.pattern()));
        }
        Ok(Self {
            js,
            events_stream,
            snapshots,
            prefix,
            max_events: DEFAULT_MAX_PERMISSION_EVENTS,
        })
    }

    pub fn with_max_events(mut self, max_events: u64) -> Self {
        self.max_events = max_events;
        self
    }

    pub async fn load(
        &self,
        subject: &PolicySubject,
    ) -> Result<ConnectionPermissionRead, ConnectionPermissionReadError> {
        let (state, revision) = self.load_state(subject).await?;
        Ok(ConnectionPermissionRead {
            subject: subject.clone(),
            state: state.0,
            stream_revision: revision,
        })
    }

    pub(super) async fn load_state(
        &self,
        subject: &PolicySubject,
    ) -> Result<(ConnectionPermissionState, u64), ConnectionPermissionReadError> {
        let stream_id = ConnectionPermissionStreamId::from_subject(subject)?;
        let resolver = ConnectionPermissionSubjects::new(self.prefix.as_str())?;
        let store = JetStreamStore::builder(self.js.clone(), self.events_stream.clone(), self.snapshots.clone())
            .with_subject_resolver(resolver);
        let response = store
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: &stream_id,
                    from: ReadFrom::Beginning,
                },
                self.max_events.saturating_add(1),
            )
            .await
            .map_err(|error| ConnectionPermissionReadError::Read(error.to_string()))?;
        if response.events.len() as u64 > self.max_events {
            return Err(ConnectionPermissionReadError::TooManyEvents);
        }
        let mut state = ConnectionPermissionState::default();
        for event in &response.events {
            let decoded = event
                .decode::<ConnectionPermissionEvent>()
                .map_err(|error| ConnectionPermissionReadError::Decode(error.to_string()))?;
            let Some(decoded) = decoded else {
                return Err(ConnectionPermissionReadError::UnknownEvent(event.event.r#type.clone()));
            };
            state = state
                .evolve(&decoded)
                .map_err(|error| ConnectionPermissionReadError::Evolve(error.to_string()))?;
        }
        let revision = response.current_position.map(|position| position.as_u64()).unwrap_or(0);
        if let Some(initialized) = state.initialized()
            && initialized.subject.as_option() != Some(subject)
        {
            return Err(ConnectionPermissionReadError::StreamIdentityMismatch);
        }
        Ok((state, revision))
    }

    pub async fn load_ref(
        &self,
        reference: &PolicyRuleRef,
    ) -> Result<ConnectionPermissionRead, ConnectionPermissionReadError> {
        if reference.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission) {
            return Err(ConnectionPermissionReadError::WrongRuleKind);
        }
        let subject = reference
            .subject
            .as_option()
            .ok_or(ConnectionPermissionReadError::MissingSubject)?;
        let read = self.load(subject).await?;
        if reference.stream_revision == 0 && read.stream_revision > 0 {
            return Err(ConnectionPermissionReadError::HistoryAppeared {
                observed: read.stream_revision,
            });
        }
        if reference.stream_revision > read.stream_revision {
            return Err(ConnectionPermissionReadError::RevisionUnavailable {
                requested: reference.stream_revision,
                observed: read.stream_revision,
            });
        }
        Ok(read)
    }
}
