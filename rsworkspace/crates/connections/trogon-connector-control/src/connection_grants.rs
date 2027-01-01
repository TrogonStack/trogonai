//! Read-only owner for `connections.grants` streams.
//!
//! [ADR 0092 Decision 12](../../../../../docs/adr/0092-third-party-connection-model.md)
//! places the grant aggregate in the connections service. [ADR 0096 Decision 2](../../../../../docs/adr/0096-connection-use-by-agents.md)
//! fixes its durable parent as the Session project, which may differ from the
//! Connection custody project. This module folds that history for callers; it
//! never issues, renews, revokes, or otherwise writes a grant.

mod constants;
pub mod workload;
use async_nats::jetstream::{self, kv};
use buffa::{Message as _, MessageField, MessageName as _};
use trogon_decider::{
    EventData, EventDecode, EventEncode, EventPayloadError, EventType, Evolve, Terminal, TerminalCheck,
};
use trogon_decider_nats::{
    JetStreamStore, ProtectedHistoryError, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope,
    SubjectScopeError, SubjectState, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    self as types, ConnectionUseMode, provider_account_ref,
};
use trogonai_connections_proto::grants::state::v1alpha1 as state_v1;
use trogonai_connections_proto::grants::v1alpha1 as v1;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleKind;
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

#[cfg(test)]
mod tests;

pub use self::constants::DEFAULT_MAX_GRANT_EVENTS;
use self::constants::MAX_SLACK_TEAM_ID_LEN;

#[derive(Debug, thiserror::Error)]
pub enum ConnectionGrantSubjectError {
    #[error("invalid grant stream subject: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("invalid grant subject scope: {0}")]
    Scope(#[from] SubjectScopeError),
    #[error("grant stream id is not subject-safe: {0}")]
    InvalidStreamId(String),
    #[error("failed to read grant subject position: {0}")]
    Position(#[from] StreamStoreError),
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionGrantReadError {
    #[error("grant reference is missing its project parent")]
    MissingParent,
    #[error("grant reference is missing its grant id")]
    MissingGrantId,
    #[error("grant stream does not preserve protected history: {0}")]
    UnprotectedHistory(#[from] ProtectedHistoryError),
    #[error("grant stream does not contain subject scope '{0}'")]
    EventSubjectScope(String),
    #[error(transparent)]
    Subject(#[from] ConnectionGrantSubjectError),
    #[error("failed to read grant history: {0}")]
    Read(String),
    #[error("failed to decode grant event: {0}")]
    Decode(String),
    #[error("invalid grant history: {0}")]
    Evolve(String),
    #[error("grant event type '{0}' is not owned by this stream")]
    UnknownEvent(String),
    #[error("grant history exceeds the bounded read limit")]
    TooManyEvents,
    #[error("grant history belongs to a different resource")]
    StreamIdentityMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionGrantEvolveError {
    #[error("grant stream already has a genesis event")]
    AlreadyPrepared,
    #[error("grant stream has no genesis event")]
    MissingGenesis,
    #[error("grant event is missing its payload")]
    MissingEvent,
    #[error("grant event is missing required field '{0}'")]
    MissingField(&'static str),
    #[error("grant event parent does not match the stream parent")]
    ParentMismatch,
    #[error("grant event identity does not match the stream")]
    IdentityMismatch,
    #[error("grant lifecycle does not allow this event")]
    LifecycleConflict,
    #[error("grant renewal must move expires_at later")]
    RenewalOutOfBounds,
    #[error("grant revocation reason is invalid")]
    InvalidRevocationReason,
}

/// The explicit no-history state of one grant stream.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionGrantState(state_v1::State);

impl Default for ConnectionGrantState {
    fn default() -> Self {
        Self(state_v1::State {
            state: Some(state_v1::state::State::Missing(Box::default())),
        })
    }
}

impl ConnectionGrantState {
    pub fn present(&self) -> Option<&state_v1::ConnectionGrant> {
        match self.0.state.as_ref() {
            Some(state_v1::state::State::Present(grant)) => Some(grant),
            _ => None,
        }
    }

    pub fn is_missing(&self) -> bool {
        self.present().is_none()
    }
}

/// One grant event envelope payload.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionGrantEvent(pub v1::ConnectionGrantEvent);

fn validate_stream_token(value: &str) -> Result<(), ConnectionGrantSubjectError> {
    if value.is_empty() || value.contains(['.', '*', '>', '\t', '\n', '\r', ' ']) {
        return Err(ConnectionGrantSubjectError::InvalidStreamId(value.to_owned()));
    }
    Ok(())
}

/// Resolves one Session-project-scoped grant stream inside a declared scope.
#[derive(Clone)]
pub struct ConnectionGrantSubjects {
    prefix: String,
    project_id: String,
    scope: SubjectScope,
}

impl ConnectionGrantSubjects {
    pub fn new(
        prefix: impl Into<String>,
        parent: &types::ProjectResourceParent,
    ) -> Result<Self, ConnectionGrantSubjectError> {
        let prefix = prefix.into();
        let project_id = parent
            .project_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        validate_stream_token(project_id)?;
        let scope = SubjectScope::new(prefix.as_str())?;
        Ok(Self {
            prefix,
            project_id: project_id.to_owned(),
            scope,
        })
    }

    fn subject(&self, grant_id: &str) -> Result<StreamSubject, ConnectionGrantSubjectError> {
        validate_stream_token(grant_id)?;
        Ok(StreamSubject::new(format!(
            "{}.{}.{}",
            self.prefix, self.project_id, grant_id
        ))?)
    }
}

impl StreamSubjectResolver<str> for ConnectionGrantSubjects {
    type Error = ConnectionGrantSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject(stream_id)?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

fn ensure_current(
    grant: &state_v1::ConnectionGrant,
    grant_id: &types::ConnectionGrantId,
    parent: &types::ProjectResourceParent,
) -> Result<(), ConnectionGrantEvolveError> {
    if grant.grant_id.as_option() != Some(grant_id) || grant.resource_parent.as_option() != Some(parent) {
        return Err(ConnectionGrantEvolveError::IdentityMismatch);
    }
    Ok(())
}

macro_rules! event_identity {
    ($grant_id:expr, $parent:expr) => {{
        let grant_id = $grant_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or(ConnectionGrantEvolveError::MissingField("grant_id"))?;
        let parent = $parent
            .as_option()
            .filter(|parent| {
                parent
                    .project_id
                    .as_option()
                    .is_some_and(|project| !project.value.is_empty())
            })
            .ok_or(ConnectionGrantEvolveError::MissingField("resource_parent"))?;
        (grant_id, parent)
    }};
}

fn timestamp_is_after(
    candidate: &buffa_types::google::protobuf::Timestamp,
    current: &buffa_types::google::protobuf::Timestamp,
) -> bool {
    (candidate.seconds, candidate.nanos) > (current.seconds, current.nanos)
}

fn valid_provider_account(account: &types::ProviderAccountRef) -> bool {
    match account.account.as_ref() {
        Some(provider_account_ref::Account::SlackTeamId(team_id)) => {
            !team_id.is_empty() && team_id.chars().count() <= MAX_SLACK_TEAM_ID_LEN
        }
        Some(provider_account_ref::Account::GithubInstallationId(installation_id)) => *installation_id > 0,
        None => false,
    }
}

fn validate_terms(terms: &v1::ConnectionGrantTerms) -> Result<(), ConnectionGrantEvolveError> {
    match terms.holder.as_ref() {
        Some(v1::connection_grant_terms::Holder::SessionAttempt(holder)) => {
            if holder.session_id.as_option().is_none()
                || holder.execution_attempt_id.is_empty()
                || holder.agent_revision_ref.as_option().is_none()
                || holder.plan_digest.as_option().is_none()
            {
                return Err(ConnectionGrantEvolveError::MissingField("holder"));
            }
        }
        Some(v1::connection_grant_terms::Holder::Workload(_)) if workload::valid_model_grant_terms(terms) => {}
        Some(v1::connection_grant_terms::Holder::Workload(holder)) => {
            let principal = holder
                .principal
                .as_option()
                .ok_or(ConnectionGrantEvolveError::MissingField("holder.principal"))?;
            let credentialed = terms
                .proxy_binding
                .as_option()
                .is_some_and(|binding| binding.credential_role.as_option().is_some());
            if principal.spiffe_id.is_empty()
                || principal.tenant.is_empty()
                || principal.project.is_empty()
                || principal.role.as_known() != Some(WorkloadRole::WORKLOAD_ROLE_FILES)
                || principal.application_id.is_some()
                || holder.purpose.as_known() != Some(WorkloadPurpose::WORKLOAD_PURPOSE_FILE_IMPORT)
                || terms.mode.as_known() != Some(ConnectionUseMode::HttpProxy)
                || terms.audience.as_known() != Some(v1::ConnectionGrantAudience::HttpProxy)
                || terms.proxy_binding.as_option().is_none()
                || terms.proxy_binding.transport_profile.as_known()
                    == Some(types::HttpTransportProfile::ModelSseHttpsV1)
                || holder.provider_account.as_option().is_some() != credentialed
                || holder
                    .provider_account
                    .as_option()
                    .is_some_and(|account| !valid_provider_account(account))
            {
                return Err(ConnectionGrantEvolveError::MissingField("holder"));
            }
        }
        None => return Err(ConnectionGrantEvolveError::MissingField("holder")),
    }
    if terms.connection_ref.as_option().is_none()
        || terms.authorization_generation == 0
        || terms.authority_ceiling.as_option().is_none()
        || terms.confirmation_key_thumbprint.as_option().is_none()
        || terms.expires_at.as_option().is_none()
        || terms.resource_parent.as_option().is_none()
    {
        return Err(ConnectionGrantEvolveError::MissingField("terms"));
    }
    if terms
        .mode
        .as_known()
        .is_none_or(|mode| mode == ConnectionUseMode::Unspecified)
        || terms
            .audience
            .as_known()
            .is_none_or(|audience| audience == v1::ConnectionGrantAudience::Unspecified)
    {
        return Err(ConnectionGrantEvolveError::MissingField("terms"));
    }
    let permit = terms
        .admitting_permit_ref
        .as_option()
        .ok_or(ConnectionGrantEvolveError::MissingField("admitting_permit_ref"))?;
    if permit.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission) || permit.stream_revision == 0 {
        return Err(ConnectionGrantEvolveError::MissingField("admitting_permit_ref"));
    }
    Ok(())
}

/// Why the grant can no longer be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectionGrantOutcome {
    Revoked,
    Expired,
}

impl ConnectionGrantOutcome {
    pub(super) fn from_lifecycle(lifecycle: Option<v1::ConnectionGrantLifecycle>) -> Option<Self> {
        match lifecycle? {
            v1::ConnectionGrantLifecycle::Revoked => Some(Self::Revoked),
            v1::ConnectionGrantLifecycle::Expired => Some(Self::Expired),
            v1::ConnectionGrantLifecycle::Unspecified
            | v1::ConnectionGrantLifecycle::Prepared
            | v1::ConnectionGrantLifecycle::Activated => None,
        }
    }
}

impl Terminal for ConnectionGrantState {
    type Outcome = ConnectionGrantOutcome;

    fn terminal_outcome(state: TerminalCheck<Self>) -> Option<Self::Outcome> {
        ConnectionGrantOutcome::from_lifecycle(state.present()?.lifecycle.as_known())
    }
}

impl Evolve<ConnectionGrantEvent> for ConnectionGrantState {
    type Error = ConnectionGrantEvolveError;

    fn evolve(self, event: &ConnectionGrantEvent) -> Result<Self, Self::Error> {
        let event = event.0.event.as_ref().ok_or(ConnectionGrantEvolveError::MissingEvent)?;
        match event {
            v1::connection_grant_event::Event::Prepared(prepared) => {
                if self.present().is_some() {
                    return Err(ConnectionGrantEvolveError::AlreadyPrepared);
                }
                let (grant_id, parent) = event_identity!(&prepared.grant_id, &prepared.resource_parent);
                let terms = prepared
                    .terms
                    .as_option()
                    .ok_or(ConnectionGrantEvolveError::MissingField("terms"))?;
                if terms.resource_parent.as_option() != Some(parent) {
                    return Err(ConnectionGrantEvolveError::ParentMismatch);
                }
                validate_terms(terms)?;
                let grant = state_v1::ConnectionGrant {
                    grant_id: MessageField::some(grant_id.clone()),
                    terms: MessageField::some(terms.clone()),
                    lifecycle: v1::ConnectionGrantLifecycle::Prepared.into(),
                    revocation_reason: None,
                    resource_parent: MessageField::some(parent.clone()),
                };
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(grant))),
                }))
            }
            v1::connection_grant_event::Event::Activated(activated) => {
                let mut grant = self
                    .present()
                    .cloned()
                    .ok_or(ConnectionGrantEvolveError::MissingGenesis)?;
                let (grant_id, parent) = event_identity!(&activated.grant_id, &activated.resource_parent);
                ensure_current(&grant, grant_id, parent)?;
                if grant.lifecycle.as_known() != Some(v1::ConnectionGrantLifecycle::Prepared) {
                    return Err(ConnectionGrantEvolveError::LifecycleConflict);
                }
                grant.lifecycle = v1::ConnectionGrantLifecycle::Activated.into();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(grant))),
                }))
            }
            v1::connection_grant_event::Event::Renewed(renewed) => {
                let mut grant = self
                    .present()
                    .cloned()
                    .ok_or(ConnectionGrantEvolveError::MissingGenesis)?;
                let (grant_id, parent) = event_identity!(&renewed.grant_id, &renewed.resource_parent);
                ensure_current(&grant, grant_id, parent)?;
                if grant.lifecycle.as_known() != Some(v1::ConnectionGrantLifecycle::Activated) {
                    return Err(ConnectionGrantEvolveError::LifecycleConflict);
                }
                let expires_at = renewed
                    .expires_at
                    .as_option()
                    .ok_or(ConnectionGrantEvolveError::MissingField("expires_at"))?;
                let current_expiry = grant
                    .terms
                    .as_option()
                    .and_then(|terms| terms.expires_at.as_option())
                    .ok_or(ConnectionGrantEvolveError::MissingField("expires_at"))?;
                if !timestamp_is_after(expires_at, current_expiry) {
                    return Err(ConnectionGrantEvolveError::RenewalOutOfBounds);
                }
                let mut terms = grant
                    .terms
                    .as_option()
                    .cloned()
                    .ok_or(ConnectionGrantEvolveError::MissingField("terms"))?;
                terms.expires_at = MessageField::some(expires_at.clone());
                grant.terms = MessageField::some(terms);
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(grant))),
                }))
            }
            v1::connection_grant_event::Event::Revoked(revoked) => {
                let mut grant = self
                    .present()
                    .cloned()
                    .ok_or(ConnectionGrantEvolveError::MissingGenesis)?;
                let (grant_id, parent) = event_identity!(&revoked.grant_id, &revoked.resource_parent);
                ensure_current(&grant, grant_id, parent)?;
                if !matches!(
                    grant.lifecycle.as_known(),
                    Some(v1::ConnectionGrantLifecycle::Prepared | v1::ConnectionGrantLifecycle::Activated)
                ) {
                    return Err(ConnectionGrantEvolveError::LifecycleConflict);
                }
                let reason = revoked
                    .reason
                    .as_known()
                    .filter(|reason| *reason != v1::ConnectionGrantRevocationReason::Unspecified)
                    .ok_or(ConnectionGrantEvolveError::InvalidRevocationReason)?;
                grant.lifecycle = v1::ConnectionGrantLifecycle::Revoked.into();
                grant.revocation_reason = Some(reason.into());
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(grant))),
                }))
            }
            v1::connection_grant_event::Event::Expired(expired) => {
                let mut grant = self
                    .present()
                    .cloned()
                    .ok_or(ConnectionGrantEvolveError::MissingGenesis)?;
                let (grant_id, parent) = event_identity!(&expired.grant_id, &expired.resource_parent);
                ensure_current(&grant, grant_id, parent)?;
                if !matches!(
                    grant.lifecycle.as_known(),
                    Some(v1::ConnectionGrantLifecycle::Prepared | v1::ConnectionGrantLifecycle::Activated)
                ) {
                    return Err(ConnectionGrantEvolveError::LifecycleConflict);
                }
                grant.lifecycle = v1::ConnectionGrantLifecycle::Expired.into();
                grant.revocation_reason = None;
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(grant))),
                }))
            }
        }
    }
}

impl EventType for ConnectionGrantEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::connection_grant_event::Event::Prepared(_)) => Ok(v1::ConnectionGrantPrepared::FULL_NAME),
            Some(v1::connection_grant_event::Event::Activated(_)) => Ok(v1::ConnectionGrantActivated::FULL_NAME),
            Some(v1::connection_grant_event::Event::Renewed(_)) => Ok(v1::ConnectionGrantRenewed::FULL_NAME),
            Some(v1::connection_grant_event::Event::Revoked(_)) => Ok(v1::ConnectionGrantRevoked::FULL_NAME),
            Some(v1::connection_grant_event::Event::Expired(_)) => Ok(v1::ConnectionGrantExpired::FULL_NAME),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventEncode for ConnectionGrantEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::connection_grant_event::Event::Prepared(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_grant_event::Event::Activated(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_grant_event::Event::Renewed(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_grant_event::Event::Revoked(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_grant_event::Event::Expired(event)) => Ok(event.encode_to_vec()),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for ConnectionGrantEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let decoded = if event.event_type == v1::ConnectionGrantPrepared::FULL_NAME {
            v1::ConnectionGrantPrepared::decode_from_slice(event.payload)
                .map(|event| v1::connection_grant_event::Event::Prepared(Box::new(event)))
        } else if event.event_type == v1::ConnectionGrantActivated::FULL_NAME {
            v1::ConnectionGrantActivated::decode_from_slice(event.payload)
                .map(|event| v1::connection_grant_event::Event::Activated(Box::new(event)))
        } else if event.event_type == v1::ConnectionGrantRenewed::FULL_NAME {
            v1::ConnectionGrantRenewed::decode_from_slice(event.payload)
                .map(|event| v1::connection_grant_event::Event::Renewed(Box::new(event)))
        } else if event.event_type == v1::ConnectionGrantRevoked::FULL_NAME {
            v1::ConnectionGrantRevoked::decode_from_slice(event.payload)
                .map(|event| v1::connection_grant_event::Event::Revoked(Box::new(event)))
        } else if event.event_type == v1::ConnectionGrantExpired::FULL_NAME {
            v1::ConnectionGrantExpired::decode_from_slice(event.payload)
                .map(|event| v1::connection_grant_event::Event::Expired(Box::new(event)))
        } else {
            return Ok(None);
        };
        match decoded {
            Ok(event) => Ok(Some(Self(v1::ConnectionGrantEvent { event: Some(event) }))),
            Err(error) => Err(EventPayloadError::Decode(error)),
        }
    }
}

/// The folded state and current stream revision of one grant.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionGrantRead {
    pub state: state_v1::State,
    pub stream_revision: u64,
}

impl ConnectionGrantRead {
    pub fn present(&self) -> Option<&state_v1::ConnectionGrant> {
        match self.state.state.as_ref() {
            Some(state_v1::state::State::Present(grant)) => Some(grant),
            _ => None,
        }
    }
}

/// Reads grant streams from one protected JetStream event stream.
#[derive(Clone)]
pub struct ConnectionGrantReader {
    js: jetstream::Context,
    events_stream: jetstream::stream::Stream,
    snapshots: kv::Store,
    prefix: String,
    max_events: u64,
}

impl ConnectionGrantReader {
    pub fn new(
        js: jetstream::Context,
        events_stream: jetstream::stream::Stream,
        snapshots: kv::Store,
        prefix: impl Into<String>,
    ) -> Result<Self, ConnectionGrantReadError> {
        let prefix = prefix.into();
        let scope = SubjectScope::new(prefix.as_str()).map_err(ConnectionGrantSubjectError::from)?;
        let config = &events_stream.cached_info().config;
        require_protected_history(config)?;
        if !config.subjects.contains(&scope.pattern()) {
            return Err(ConnectionGrantReadError::EventSubjectScope(scope.pattern()));
        }
        Ok(Self {
            js,
            events_stream,
            snapshots,
            prefix,
            max_events: DEFAULT_MAX_GRANT_EVENTS,
        })
    }

    pub fn with_max_events(mut self, max_events: u64) -> Self {
        self.max_events = max_events;
        self
    }

    pub async fn load(
        &self,
        parent: &types::ProjectResourceParent,
        grant_id: &str,
    ) -> Result<ConnectionGrantRead, ConnectionGrantReadError> {
        if grant_id.is_empty() {
            return Err(ConnectionGrantReadError::MissingGrantId);
        }
        let resolver = ConnectionGrantSubjects::new(self.prefix.as_str(), parent)?;
        let store = JetStreamStore::builder(self.js.clone(), self.events_stream.clone(), self.snapshots.clone())
            .with_subject_resolver(resolver);
        let response = store
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: grant_id,
                    from: ReadFrom::Beginning,
                },
                self.max_events.saturating_add(1),
            )
            .await
            .map_err(|error| ConnectionGrantReadError::Read(error.to_string()))?;
        if response.events.len() as u64 > self.max_events {
            return Err(ConnectionGrantReadError::TooManyEvents);
        }
        let mut state = ConnectionGrantState::default();
        for event in &response.events {
            let decoded = event
                .decode::<ConnectionGrantEvent>()
                .map_err(|error| ConnectionGrantReadError::Decode(error.to_string()))?;
            let Some(decoded) = decoded else {
                return Err(ConnectionGrantReadError::UnknownEvent(event.event.r#type.clone()));
            };
            state = state
                .evolve(&decoded)
                .map_err(|error| ConnectionGrantReadError::Evolve(error.to_string()))?;
        }
        let revision = response.current_position.map(|position| position.as_u64()).unwrap_or(0);
        if let Some(grant) = state.present()
            && (grant.grant_id.as_option().map(|id| id.value.as_str()) != Some(grant_id)
                || grant.resource_parent.as_option() != Some(parent))
        {
            return Err(ConnectionGrantReadError::StreamIdentityMismatch);
        }
        Ok(ConnectionGrantRead {
            state: state.0,
            stream_revision: revision,
        })
    }

    pub async fn load_ref(
        &self,
        reference: &types::ConnectionGrantRef,
    ) -> Result<ConnectionGrantRead, ConnectionGrantReadError> {
        let parent = reference
            .resource_parent
            .as_option()
            .ok_or(ConnectionGrantReadError::MissingParent)?;
        let grant_id = reference
            .grant_id
            .as_option()
            .map(|id| id.value.as_str())
            .filter(|id| !id.is_empty())
            .ok_or(ConnectionGrantReadError::MissingGrantId)?;
        self.load(parent, grant_id).await
    }
}
