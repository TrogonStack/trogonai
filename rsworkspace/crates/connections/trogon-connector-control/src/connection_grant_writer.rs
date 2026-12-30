//! ConnectionGrant command writer.
//!
//! The connections service is the only writer of `connections.grants` streams.
//! This module composes the protected reader's subject resolver, state fold and
//! event codec with one Decider per generated command. It does not accept
//! transport identity as authority: the caller supplies a scope derived from
//! authenticated service context, and every write is checked against a
//! [`ConnectionGrantAuthority`] implementation.
//!
//! Production authority remains an external readiness dependency. The
//! implementation must read the authoritative Session and execution attempt,
//! verify the Ready attestation and its confirmation-key thumbprint, decode the
//! immutable SessionExecutionPlan, and locate the exact ResolvedConnectionUse.
//! It must also prove the authenticated tenant and Session project. No
//! provider network path or credential material belongs here.

use std::{sync::Arc, time::Duration};

use async_nats::jetstream::{self, kv};
use async_trait::async_trait;
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_decider::{Active, Decider, Decision, Evolve as _, Terminal as _, WritePrecondition};
use trogon_decider_nats::{
    JetStreamStore, JetStreamStoreError, ProtectedHistoryError, SubjectScope, require_protected_history,
};
use trogon_decider_runtime::{
    CommandExecution, CommandId, EventDecodeOutcome, EventEncode as _, EventId, EventIdentity, EventPayloadError,
    EventType as _, ReadFrom, ReadStreamRequest, ReplayLimit, StreamEvent, StreamPosition, StreamRead as _,
};
use trogonai_proto::agents::agents::v1alpha1::AgentRevisionRef;
use trogonai_proto::connections::admission::v1alpha1::ResolvedConnectionUse;
use trogonai_proto::connections::grants::state::v1alpha1 as state_v1;
use trogonai_proto::connections::grants::v1alpha1 as v1;
use trogonai_proto::connections::types::v1alpha1::{self as types, ConnectionUseMode};
use trogonai_proto::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_proto::policy::connection_permissions::v1alpha1::WorkloadPurpose;
use trogonai_proto::policy::subjects::v1alpha1::PolicyRuleKind;
use trogonai_proto::session::sessions::v1alpha1::SessionId;

use crate::connection_grants::workload::{
    self, WorkloadCaller, WorkloadGrantCommand, WorkloadGrantError, WorkloadGrantFacts, WorkloadGrantRenewal,
    WorkloadGrantRequest,
};
use crate::connection_grants::{
    ConnectionGrantEvent, ConnectionGrantEvolveError, ConnectionGrantState, ConnectionGrantSubjectError,
    ConnectionGrantSubjects,
};

pub mod model;

#[cfg(test)]
mod tests;

/// One authenticated tenant scope. It must be derived from verified service
/// context, never copied from a command payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionGrantTenantId(String);

impl ConnectionGrantTenantId {
    pub fn new(value: impl Into<String>) -> Result<Self, ConnectionGrantScopeError> {
        let value = value.into();
        if !valid_scope_token(&value) {
            return Err(ConnectionGrantScopeError::InvalidTenant);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Exact tenant and Session project under which a grant command is admitted.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionGrantScope {
    tenant_id: ConnectionGrantTenantId,
    resource_parent: types::ProjectResourceParent,
}

impl ConnectionGrantScope {
    pub fn new(
        tenant_id: ConnectionGrantTenantId,
        resource_parent: types::ProjectResourceParent,
    ) -> Result<Self, ConnectionGrantScopeError> {
        let project = resource_parent
            .project_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        if !valid_scope_token(project) {
            return Err(ConnectionGrantScopeError::InvalidProject);
        }
        Ok(Self {
            tenant_id,
            resource_parent,
        })
    }

    pub fn tenant_id(&self) -> &ConnectionGrantTenantId {
        &self.tenant_id
    }

    pub fn resource_parent(&self) -> &types::ProjectResourceParent {
        &self.resource_parent
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionGrantScopeError {
    #[error("tenant id is empty or not a single NATS-safe token")]
    InvalidTenant,
    #[error("Session project id is empty or not a single NATS-safe token")]
    InvalidProject,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionGrantCommandError {
    #[error("connection grant command is invalid: {0}")]
    Invalid(&'static str),
    #[error("connection grant identity does not match its stream")]
    IdentityMismatch,
    #[error("connection grant already exists")]
    AlreadyExists,
    #[error("connection grant does not exist")]
    NotFound,
    #[error("connection grant lifecycle does not admit this command")]
    LifecycleConflict,
    #[error("connection grant issuance is not authorized by the live Session and plan")]
    IssuanceRefused,
    #[error("connection grant renewal is outside the attempt bounds")]
    RenewalOutOfBounds,
    #[error("connection grant has not reached its expiry")]
    NotYetExpired,
    #[error("connection grant has not remained Prepared past the reconciliation timeout")]
    NotOrphaned,
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionGrantAuthorityError {
    #[error("connection grant authority denied the command")]
    Denied,
    #[error("connection grant authority is unavailable: {0}")]
    Unavailable(#[source] Box<dyn std::error::Error + Send + Sync>),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionGrantAuthorityDataError {
    #[error("authoritative connection grant facts are invalid: {0}")]
    Invalid(&'static str),
}

/// Ready is represented as a state, not a caller-set boolean. The key
/// thumbprint exists only after the authority has verified the Ready
/// attestation. Attempt end is required before a bounded expiry can be issued.
#[derive(Clone, Debug, PartialEq)]
pub enum AuthoritativeAttemptReadiness {
    NotReady,
    Ready {
        attested_confirmation_key_thumbprint: types::Digest,
        attempt_ends_at: Timestamp,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuthoritativeExecutionAttempt {
    execution_attempt_id: String,
    plan_digest: types::Digest,
    readiness: AuthoritativeAttemptReadiness,
}

impl AuthoritativeExecutionAttempt {
    pub fn new(
        execution_attempt_id: impl Into<String>,
        plan_digest: types::Digest,
        readiness: AuthoritativeAttemptReadiness,
    ) -> Result<Self, ConnectionGrantAuthorityDataError> {
        let execution_attempt_id = execution_attempt_id.into();
        if execution_attempt_id.is_empty() {
            return Err(ConnectionGrantAuthorityDataError::Invalid(
                "execution attempt id is empty",
            ));
        }
        require_digest(&plan_digest, "attempt plan digest")?;
        if let AuthoritativeAttemptReadiness::Ready {
            attested_confirmation_key_thumbprint,
            attempt_ends_at,
        } = &readiness
        {
            require_digest(
                attested_confirmation_key_thumbprint,
                "attested confirmation key thumbprint",
            )?;
            require_timestamp(attempt_ends_at, "attempt end")?;
        }
        Ok(Self {
            execution_attempt_id,
            plan_digest,
            readiness,
        })
    }

    pub fn execution_attempt_id(&self) -> &str {
        &self.execution_attempt_id
    }

    pub fn plan_digest(&self) -> &types::Digest {
        &self.plan_digest
    }

    pub fn readiness(&self) -> &AuthoritativeAttemptReadiness {
        &self.readiness
    }
}

/// The complete external authority view needed for one grant command.
///
/// `resolved_use` must come from the Session's immutable plan, not from the
/// command. `active_attempt` may be absent for cleanup operations after the
/// attempt ended, but Prepare, Activate and Renew require a Ready attempt.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthoritativeConnectionGrant {
    tenant_id: ConnectionGrantTenantId,
    resource_parent: types::ProjectResourceParent,
    session_id: SessionId,
    agent_revision_ref: AgentRevisionRef,
    plan_digest: types::Digest,
    resolved_use: ResolvedConnectionUse,
    active_attempt: Option<AuthoritativeExecutionAttempt>,
}

impl AuthoritativeConnectionGrant {
    pub fn new(
        tenant_id: ConnectionGrantTenantId,
        resource_parent: types::ProjectResourceParent,
        session_id: SessionId,
        agent_revision_ref: AgentRevisionRef,
        plan_digest: types::Digest,
        resolved_use: ResolvedConnectionUse,
        active_attempt: Option<AuthoritativeExecutionAttempt>,
    ) -> Result<Self, ConnectionGrantAuthorityDataError> {
        if session_id.value.is_empty() {
            return Err(ConnectionGrantAuthorityDataError::Invalid("session id is empty"));
        }
        if resource_parent
            .project_id
            .as_option()
            .is_none_or(|project| project.value.is_empty())
        {
            return Err(ConnectionGrantAuthorityDataError::Invalid("Session project is missing"));
        }
        validate_agent_revision_ref(&agent_revision_ref)?;
        require_digest(&plan_digest, "plan digest")?;
        validate_resolved_use(&resolved_use)?;
        if let Some(attempt) = &active_attempt
            && attempt.plan_digest != plan_digest
        {
            return Err(ConnectionGrantAuthorityDataError::Invalid(
                "active attempt belongs to another plan",
            ));
        }
        Ok(Self {
            tenant_id,
            resource_parent,
            session_id,
            agent_revision_ref,
            plan_digest,
            resolved_use,
            active_attempt,
        })
    }

    pub fn tenant_id(&self) -> &ConnectionGrantTenantId {
        &self.tenant_id
    }

    pub fn resource_parent(&self) -> &types::ProjectResourceParent {
        &self.resource_parent
    }

    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    pub fn agent_revision_ref(&self) -> &AgentRevisionRef {
        &self.agent_revision_ref
    }

    pub fn plan_digest(&self) -> &types::Digest {
        &self.plan_digest
    }

    pub fn resolved_use(&self) -> &ResolvedConnectionUse {
        &self.resolved_use
    }

    pub fn active_attempt(&self) -> Option<&AuthoritativeExecutionAttempt> {
        self.active_attempt.as_ref()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionGrantOperation {
    Prepare,
    Activate,
    Renew,
    Revoke,
    Expire,
    ReconcileOrphan,
}

/// Operation-specific facts the authority may need for live policy checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionGrantAuthorityRequest {
    operation: ConnectionGrantOperation,
    revocation_reason: Option<v1::ConnectionGrantRevocationReason>,
}

impl ConnectionGrantAuthorityRequest {
    pub const fn new(operation: ConnectionGrantOperation) -> Self {
        Self {
            operation,
            revocation_reason: None,
        }
    }

    pub const fn with_revocation_reason(mut self, reason: v1::ConnectionGrantRevocationReason) -> Self {
        self.revocation_reason = Some(reason);
        self
    }

    pub const fn operation(&self) -> ConnectionGrantOperation {
        self.operation
    }

    pub const fn revocation_reason(&self) -> Option<v1::ConnectionGrantRevocationReason> {
        self.revocation_reason
    }
}

/// External Session, plan, attestation and tenant/project authority.
///
/// Implementations are trusted authority adapters, not request handlers. They
/// must return [`ConnectionGrantAuthorityError::Denied`] when any required
/// fact is missing, stale, or belongs to another tenant/project. There is no
/// production allow-all implementation.
#[async_trait]
pub trait ConnectionGrantAuthority: Send + Sync {
    async fn authorize_prepare(
        &self,
        scope: &ConnectionGrantScope,
        command: &v1::PrepareConnectionGrant,
    ) -> Result<AuthoritativeConnectionGrant, ConnectionGrantAuthorityError>;

    async fn authorize_existing(
        &self,
        scope: &ConnectionGrantScope,
        request: ConnectionGrantAuthorityRequest,
        grant: &state_v1::ConnectionGrant,
    ) -> Result<AuthoritativeConnectionGrant, ConnectionGrantAuthorityError>;
}

/// External authority for a workload-held grant. Implementations return the
/// live registration, connection, permit, and release facts connector control
/// checks; they never return caller-supplied authority.
#[async_trait]
pub trait WorkloadConnectionGrantAuthority: Send + Sync {
    async fn authorize_workload_prepare(
        &self,
        scope: &ConnectionGrantScope,
        caller: &WorkloadCaller,
        request: &WorkloadGrantRequest,
    ) -> Result<WorkloadGrantFacts, ConnectionGrantAuthorityError>;

    async fn authorize_workload_existing(
        &self,
        scope: &ConnectionGrantScope,
        caller: &WorkloadCaller,
        request: ConnectionGrantAuthorityRequest,
        grant: &state_v1::ConnectionGrant,
    ) -> Result<WorkloadGrantFacts, ConnectionGrantAuthorityError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkloadSystemAction {
    Expire,
    ReconcileOrphan,
    RevokeConnectionStanding,
    RevokeAuthorizationGeneration,
    RevokePermit,
    RevokeRegistration,
}

/// Independent authority for lifecycle actions that do not belong to the
/// workload holder, such as registration-ended revocation after the
/// registration is gone.
#[async_trait]
pub trait WorkloadConnectionGrantSystemAuthority: Send + Sync {
    async fn authorize_system_action(
        &self,
        scope: &ConnectionGrantScope,
        action: WorkloadSystemAction,
        grant: &state_v1::ConnectionGrant,
    ) -> Result<(), ConnectionGrantAuthorityError>;
}

/// Fail-closed authority for deployments that have not supplied a real one.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllConnectionGrantAuthority;

#[async_trait]
impl ConnectionGrantAuthority for DenyAllConnectionGrantAuthority {
    async fn authorize_prepare(
        &self,
        _scope: &ConnectionGrantScope,
        _command: &v1::PrepareConnectionGrant,
    ) -> Result<AuthoritativeConnectionGrant, ConnectionGrantAuthorityError> {
        Err(ConnectionGrantAuthorityError::Denied)
    }

    async fn authorize_existing(
        &self,
        _scope: &ConnectionGrantScope,
        _request: ConnectionGrantAuthorityRequest,
        _grant: &state_v1::ConnectionGrant,
    ) -> Result<AuthoritativeConnectionGrant, ConnectionGrantAuthorityError> {
        Err(ConnectionGrantAuthorityError::Denied)
    }
}

pub trait ConnectionGrantClock: Send + Sync {
    fn now(&self) -> Timestamp;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemConnectionGrantClock;

impl ConnectionGrantClock for SystemConnectionGrantClock {
    fn now(&self) -> Timestamp {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        Timestamp {
            seconds: now.as_secs() as i64,
            nanos: now.subsec_nanos() as i32,
            ..Default::default()
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionGrantWriteError {
    #[error("invalid connection grant writer configuration: {0}")]
    InvalidConfiguration(&'static str),
    #[error("connection grant scope is invalid: {0}")]
    Scope(#[from] ConnectionGrantScopeError),
    #[error("connection grant subject is invalid: {0}")]
    Subject(#[from] ConnectionGrantSubjectError),
    #[error("connection grant event history is not protected: {0}")]
    UnprotectedHistory(#[from] ProtectedHistoryError),
    #[error("connection grant event stream does not cover the configured subject scope")]
    EventSubjectScope,
    #[error("connection grant authority failed: {0}")]
    Authority(#[from] ConnectionGrantAuthorityError),
    #[error("authoritative connection grant facts are invalid: {0}")]
    AuthorityData(#[from] ConnectionGrantAuthorityDataError),
    #[error("connection grant authority does not match the command scope: {0}")]
    AuthorityMismatch(&'static str),
    #[error("connection grant expected revision must be positive")]
    InvalidExpectedRevision,
    #[error("connection grant command id was already used for different command content")]
    CommandIdConflict,
    #[error("connection grant stream revision conflict")]
    RevisionConflict,
    #[error("connection grant history read failed: {0}")]
    Read(#[from] JetStreamStoreError<ConnectionGrantSubjectError>),
    #[error("connection grant event decoding failed: {0}")]
    Decode(#[from] EventPayloadError<buffa::DecodeError>),
    #[error("connection grant history evolution failed: {0}")]
    Evolve(#[from] ConnectionGrantEvolveError),
    #[error("connection grant history contains an unknown event type")]
    UnknownEvent,
    #[error("connection grant history belongs to another grant or Session project")]
    StreamIdentityMismatch,
    #[error("connection grant history exceeds the configured replay bound")]
    TooManyEvents,
    #[error("connection grant command was rejected: {0}")]
    Command(#[from] ConnectionGrantCommandError),
    #[error("workload grant decision failed: {0}")]
    Workload(#[from] WorkloadGrantError),
    #[error("connection grant command execution failed: {0}")]
    Execute(#[source] Box<dyn std::error::Error + Send + Sync>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionGrantWriteOutcome {
    Appended,
    Unchanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionGrantWrite {
    pub stream_revision: u64,
    pub event_id: Option<EventId>,
    pub outcome: ConnectionGrantWriteOutcome,
}

#[derive(Clone)]
pub struct ConnectionGrantWriter {
    js: jetstream::Context,
    events_stream: jetstream::stream::Stream,
    snapshots: kv::Store,
    prefix: String,
    authority: Arc<dyn ConnectionGrantAuthority>,
    workload_authority: Option<Arc<dyn WorkloadConnectionGrantAuthority>>,
    workload_system_authority: Option<Arc<dyn WorkloadConnectionGrantSystemAuthority>>,
    clock: Arc<dyn ConnectionGrantClock>,
    orphan_timeout: Duration,
    max_events: u64,
}

impl ConnectionGrantWriter {
    pub fn new(
        js: jetstream::Context,
        events_stream: jetstream::stream::Stream,
        snapshots: kv::Store,
        prefix: impl Into<String>,
        authority: Arc<dyn ConnectionGrantAuthority>,
        clock: Arc<dyn ConnectionGrantClock>,
        orphan_timeout: Duration,
    ) -> Result<Self, ConnectionGrantWriteError> {
        let prefix = prefix.into();
        let scope = SubjectScope::new(prefix.as_str()).map_err(ConnectionGrantSubjectError::from)?;
        let config = &events_stream.cached_info().config;
        require_protected_history(config)?;
        if !config.subjects.contains(&scope.pattern()) {
            return Err(ConnectionGrantWriteError::EventSubjectScope);
        }
        if orphan_timeout.is_zero() {
            return Err(ConnectionGrantWriteError::InvalidConfiguration(
                "orphan reconciliation timeout must be positive",
            ));
        }
        Ok(Self {
            js,
            events_stream,
            snapshots,
            prefix,
            authority,
            workload_authority: None,
            workload_system_authority: None,
            clock,
            orphan_timeout,
            max_events: crate::connection_grants::DEFAULT_MAX_GRANT_EVENTS,
        })
    }

    pub fn with_workload_authority(mut self, authority: Arc<dyn WorkloadConnectionGrantAuthority>) -> Self {
        self.workload_authority = Some(authority);
        self
    }

    pub fn with_workload_system_authority(
        mut self,
        authority: Arc<dyn WorkloadConnectionGrantSystemAuthority>,
    ) -> Self {
        self.workload_system_authority = Some(authority);
        self
    }

    pub fn with_max_events(mut self, max_events: u64) -> Self {
        self.max_events = max_events.max(1);
        self
    }

    pub async fn prepare(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        command: &PrepareConnectionGrant,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_command_scope(scope, command.0.resource_parent.as_option(), command.grant_id())?;
        self.validate_terms_for_command(&command.0)?;
        let grant_id = command.grant_id();
        let history = self.read_history(scope, grant_id).await?;
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, command, None)
            .await?
        {
            return Ok(write);
        }
        if history.state.present().is_some() {
            return Err(ConnectionGrantCommandError::AlreadyExists.into());
        }
        let authority = self.authority.authorize_prepare(scope, &command.0).await?;
        self.validate_prepare(scope, &command.0, &authority)?;
        match self.execute(scope, command_id, command, None).await {
            Err(ConnectionGrantWriteError::RevisionConflict)
                if self.read_history(scope, grant_id).await?.state.present().is_some() =>
            {
                Err(ConnectionGrantCommandError::AlreadyExists.into())
            }
            result => result,
        }
    }

    pub async fn activate(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        command: &ActivateConnectionGrant,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(expected_revision)?;
        self.require_command_scope(scope, command.0.resource_parent.as_option(), command.grant_id())?;
        let grant_id = command.grant_id();
        let history = self.read_history(scope, grant_id).await?;
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        match grant.lifecycle.as_known() {
            Some(v1::ConnectionGrantLifecycle::Activated) => {
                return Ok(unchanged(history.stream_revision));
            }
            Some(v1::ConnectionGrantLifecycle::Prepared) => {}
            _ => return Err(ConnectionGrantCommandError::LifecycleConflict.into()),
        }
        let authority = self
            .authority
            .authorize_existing(
                scope,
                ConnectionGrantAuthorityRequest::new(ConnectionGrantOperation::Activate),
                grant,
            )
            .await?;
        self.validate_existing(scope, grant, &authority, ConnectionGrantOperation::Activate)?;
        let now = self.clock.now();
        let (_, attempt_ends_at) = require_ready_attempt(grant, &authority, &now)?;
        let expires_at = grant_expiry(grant)?;
        if timestamp_le(expires_at, &now) || timestamp_gt(expires_at, attempt_ends_at) {
            return Err(ConnectionGrantCommandError::IssuanceRefused.into());
        }
        self.execute(scope, command_id, command, Some(expected_revision)).await
    }

    pub async fn prepare_workload(
        &self,
        scope: &ConnectionGrantScope,
        caller: &WorkloadCaller,
        command_id: CommandId,
        request: &WorkloadGrantRequest,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        if !matches!(
            request.purpose,
            WorkloadPurpose::FileImport | WorkloadPurpose::ModelInference
        ) {
            return Err(WorkloadGrantError::WrongPurpose.into());
        }
        let grant_id = request.grant_id.value.as_str();
        self.require_command_scope(scope, Some(scope.resource_parent()), grant_id)?;
        let history = self.read_history(scope, grant_id).await?;
        if history.state.present().is_some() {
            let terms = recorded_prepared_terms(&history)?.ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
            let holder = workload::workload_holder(&terms).ok_or(WorkloadGrantError::NotWorkloadHeld)?;
            workload::require_same_caller(&terms, caller)?;
            let (connection_ref, proxy_binding_id) =
                workload::request_target(&terms).map_err(|_| ConnectionGrantWriteError::StreamIdentityMismatch)?;
            if holder.purpose.as_known() != Some(request.purpose)
                || holder.provider_account.as_option() != request.provider_account.as_ref()
                || terms.expires_at.as_option() != Some(&request.expires_at)
                || request.connection_ref != connection_ref
                || request.proxy_binding_id != proxy_binding_id
            {
                return Err(ConnectionGrantWriteError::CommandIdConflict);
            }
            let command = PrepareConnectionGrant(v1::PrepareConnectionGrant {
                grant_id: request.grant_id.clone().into(),
                terms: MessageField::some(terms),
                resource_parent: MessageField::some(scope.resource_parent().clone()),
            });
            if let Some(write) = self
                .recover_from_history(scope, &history, command_id, &command, None)
                .await?
            {
                return Ok(write);
            }
            return Err(ConnectionGrantCommandError::AlreadyExists.into());
        }
        let authority = self
            .workload_authority
            .as_ref()
            .ok_or(ConnectionGrantAuthorityError::Denied)?;
        let facts = authority.authorize_workload_prepare(scope, caller, request).await?;
        self.require_workload_facts_scope(scope, &facts)?;
        let now = self.clock.now();
        let terms = workload::decide_workload_grant(&facts, caller, request, &now)?;
        let command = PrepareConnectionGrant(v1::PrepareConnectionGrant {
            grant_id: MessageField::some(request.grant_id.clone()),
            terms: MessageField::some(terms),
            resource_parent: MessageField::some(scope.resource_parent().clone()),
        });
        self.validate_workload_terms_for_command(&command.0)?;
        match self.execute(scope, command_id, &command, None).await {
            Err(ConnectionGrantWriteError::RevisionConflict)
                if self.read_history(scope, grant_id).await?.state.present().is_some() =>
            {
                Err(ConnectionGrantCommandError::AlreadyExists.into())
            }
            result => result,
        }
    }

    pub async fn activate_workload(
        &self,
        scope: &ConnectionGrantScope,
        caller: &WorkloadCaller,
        command_id: CommandId,
        request: &WorkloadGrantCommand,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(expected_revision)?;
        self.require_command_scope(scope, Some(scope.resource_parent()), request.grant_id.value.as_str())?;
        let grant_id = request.grant_id.value.as_str();
        let history = self.read_history(scope, grant_id).await?;
        if let Some(existing) = history.state.present() {
            let terms = existing
                .terms
                .as_option()
                .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
            workload::require_same_caller(terms, caller)?;
        }
        let command = ActivateConnectionGrant(v1::ActivateConnectionGrant {
            grant_id: MessageField::some(request.grant_id.clone()),
            resource_parent: MessageField::some(scope.resource_parent().clone()),
        });
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, &command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        match grant.lifecycle.as_known() {
            Some(v1::ConnectionGrantLifecycle::Activated) => {
                return Ok(unchanged(history.stream_revision));
            }
            Some(v1::ConnectionGrantLifecycle::Prepared) => {}
            _ => return Err(ConnectionGrantCommandError::LifecycleConflict.into()),
        }
        let terms = grant
            .terms
            .as_option()
            .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
        let authority = self
            .workload_authority
            .as_ref()
            .ok_or(ConnectionGrantAuthorityError::Denied)?;
        let facts = authority
            .authorize_workload_existing(
                scope,
                caller,
                ConnectionGrantAuthorityRequest::new(ConnectionGrantOperation::Activate),
                grant,
            )
            .await?;
        self.require_workload_facts_scope(scope, &facts)?;
        let now = self.clock.now();
        workload::validate_workload_grant(terms, &facts, caller, &now)?;
        self.execute(scope, command_id, &command, Some(expected_revision)).await
    }

    pub async fn renew_workload(
        &self,
        scope: &ConnectionGrantScope,
        caller: &WorkloadCaller,
        command_id: CommandId,
        request: &WorkloadGrantRenewal,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(expected_revision)?;
        self.require_command_scope(scope, Some(scope.resource_parent()), request.grant_id.value.as_str())?;
        let grant_id = request.grant_id.value.as_str();
        let history = self.read_history(scope, grant_id).await?;
        if let Some(existing) = history.state.present() {
            let terms = existing
                .terms
                .as_option()
                .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
            workload::require_same_caller(terms, caller)?;
        }
        let command = RenewConnectionGrant(v1::RenewConnectionGrant {
            grant_id: MessageField::some(request.grant_id.clone()),
            expires_at: MessageField::some(request.expires_at.clone()),
            resource_parent: MessageField::some(scope.resource_parent().clone()),
        });
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, &command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        if grant.lifecycle.as_known() != Some(v1::ConnectionGrantLifecycle::Activated) {
            return Err(ConnectionGrantCommandError::LifecycleConflict.into());
        }
        let terms = grant
            .terms
            .as_option()
            .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
        let holder = workload::workload_holder(terms).ok_or(WorkloadGrantError::NotWorkloadHeld)?;
        let authority = self
            .workload_authority
            .as_ref()
            .ok_or(ConnectionGrantAuthorityError::Denied)?;
        let facts = authority
            .authorize_workload_existing(
                scope,
                caller,
                ConnectionGrantAuthorityRequest::new(ConnectionGrantOperation::Renew),
                grant,
            )
            .await?;
        self.require_workload_facts_scope(scope, &facts)?;
        let now = self.clock.now();
        let (connection_ref, proxy_binding_id) = workload::request_target(terms)?;
        let request = WorkloadGrantRequest {
            grant_id: request.grant_id.clone(),
            connection_ref,
            proxy_binding_id,
            purpose: holder.purpose.as_known().ok_or(WorkloadGrantError::WrongPurpose)?,
            provider_account: holder.provider_account.as_option().cloned(),
            expires_at: request.expires_at.clone(),
        };
        workload::renew_workload_grant(terms, &facts, caller, &request, &now)?;
        self.execute(scope, command_id, &command, Some(expected_revision)).await
    }

    pub async fn revoke_workload_for_connection(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        request: &WorkloadGrantCommand,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.revoke_workload_system(
            scope,
            command_id,
            request,
            v1::ConnectionGrantRevocationReason::ConnectionRevoked,
            WorkloadSystemAction::RevokeConnectionStanding,
            expected_revision,
        )
        .await
    }

    pub async fn revoke_workload_for_generation(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        request: &WorkloadGrantCommand,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.revoke_workload_system(
            scope,
            command_id,
            request,
            v1::ConnectionGrantRevocationReason::ConnectionRevoked,
            WorkloadSystemAction::RevokeAuthorizationGeneration,
            expected_revision,
        )
        .await
    }

    pub async fn revoke_workload_for_permit(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        request: &WorkloadGrantCommand,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.revoke_workload_system(
            scope,
            command_id,
            request,
            v1::ConnectionGrantRevocationReason::PermitRemoved,
            WorkloadSystemAction::RevokePermit,
            expected_revision,
        )
        .await
    }

    pub async fn revoke_workload_for_registration(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        request: &WorkloadGrantCommand,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.revoke_workload_system(
            scope,
            command_id,
            request,
            v1::ConnectionGrantRevocationReason::ConnectionRevoked,
            WorkloadSystemAction::RevokeRegistration,
            expected_revision,
        )
        .await
    }

    async fn revoke_workload_system(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        request: &WorkloadGrantCommand,
        reason: v1::ConnectionGrantRevocationReason,
        action: WorkloadSystemAction,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(expected_revision)?;
        workload::validate_workload_revocation(reason)?;
        self.require_command_scope(scope, Some(scope.resource_parent()), request.grant_id.value.as_str())?;
        let grant_id = request.grant_id.value.as_str();
        let history = self.read_history(scope, grant_id).await?;
        let command = RevokeConnectionGrant(v1::RevokeConnectionGrant {
            grant_id: MessageField::some(request.grant_id.clone()),
            reason: reason.into(),
            resource_parent: MessageField::some(scope.resource_parent().clone()),
        });
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        workload::workload_holder(
            grant
                .terms
                .as_option()
                .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?,
        )
        .ok_or(WorkloadGrantError::NotWorkloadHeld)?;
        if let Err(error) = self
            .workload_system_authority
            .as_ref()
            .ok_or(ConnectionGrantAuthorityError::Denied)?
            .authorize_system_action(scope, action, grant)
            .await
        {
            return Err(error.into());
        }
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, &command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        if history.state.terminal_outcome().is_some() {
            return Ok(unchanged(history.stream_revision));
        }
        self.execute(scope, command_id, &command, Some(expected_revision)).await
    }

    pub async fn expire_workload(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        request: &WorkloadGrantCommand,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(expected_revision)?;
        self.require_command_scope(scope, Some(scope.resource_parent()), request.grant_id.value.as_str())?;
        let grant_id = request.grant_id.value.as_str();
        let history = self.read_history(scope, grant_id).await?;
        let command = ExpireConnectionGrant(v1::ExpireConnectionGrant {
            grant_id: MessageField::some(request.grant_id.clone()),
            resource_parent: MessageField::some(scope.resource_parent().clone()),
        });
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        workload::workload_holder(
            grant
                .terms
                .as_option()
                .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?,
        )
        .ok_or(WorkloadGrantError::NotWorkloadHeld)?;
        let authority = self
            .workload_system_authority
            .as_ref()
            .ok_or(ConnectionGrantAuthorityError::Denied)?;
        authority
            .authorize_system_action(scope, WorkloadSystemAction::Expire, grant)
            .await?;
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, &command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        if history.state.terminal_outcome().is_some() {
            return Ok(unchanged(history.stream_revision));
        }
        if timestamp_gt(grant_expiry(grant)?, &self.clock.now()) {
            return Err(ConnectionGrantCommandError::NotYetExpired.into());
        }
        self.execute(scope, command_id, &command, Some(expected_revision)).await
    }

    pub async fn revoke_orphaned_workload(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        request: &WorkloadGrantCommand,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(expected_revision)?;
        self.require_command_scope(scope, Some(scope.resource_parent()), request.grant_id.value.as_str())?;
        let grant_id = request.grant_id.value.as_str();
        let history = self.read_history(scope, grant_id).await?;
        let command = RevokeOrphanedConnectionGrant(v1::RevokeOrphanedConnectionGrant {
            grant_id: MessageField::some(request.grant_id.clone()),
            resource_parent: MessageField::some(scope.resource_parent().clone()),
        });
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        workload::workload_holder(
            grant
                .terms
                .as_option()
                .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?,
        )
        .ok_or(WorkloadGrantError::NotWorkloadHeld)?;
        let authority = self
            .workload_system_authority
            .as_ref()
            .ok_or(ConnectionGrantAuthorityError::Denied)?;
        authority
            .authorize_system_action(scope, WorkloadSystemAction::ReconcileOrphan, grant)
            .await?;
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, &command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        if history.state.terminal_outcome().is_some() {
            return Ok(unchanged(history.stream_revision));
        }
        if grant.lifecycle.as_known() != Some(v1::ConnectionGrantLifecycle::Prepared) {
            return Err(ConnectionGrantCommandError::LifecycleConflict.into());
        }
        let genesis = history
            .genesis_recorded_at
            .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
        if !orphan_timeout_elapsed(genesis, self.orphan_timeout, &self.clock.now()) {
            return Err(ConnectionGrantCommandError::NotOrphaned.into());
        }
        self.execute(scope, command_id, &command, Some(expected_revision)).await
    }

    pub async fn renew(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        command: &RenewConnectionGrant,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(expected_revision)?;
        self.require_command_scope(scope, command.0.resource_parent.as_option(), command.grant_id())?;
        let grant_id = command.grant_id();
        let history = self.read_history(scope, grant_id).await?;
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        if grant.lifecycle.as_known() != Some(v1::ConnectionGrantLifecycle::Activated) {
            return Err(ConnectionGrantCommandError::LifecycleConflict.into());
        }
        let authority = self
            .authority
            .authorize_existing(
                scope,
                ConnectionGrantAuthorityRequest::new(ConnectionGrantOperation::Renew),
                grant,
            )
            .await?;
        self.validate_existing(scope, grant, &authority, ConnectionGrantOperation::Renew)?;
        let now = self.clock.now();
        let (_, attempt_ends_at) = require_ready_attempt(grant, &authority, &now)?;
        let current_expiry = grant_expiry(grant)?;
        let new_expiry = command
            .0
            .expires_at
            .as_option()
            .ok_or(ConnectionGrantCommandError::Invalid("expires_at is missing"))?;
        require_timestamp(new_expiry, "renewed expiry").map_err(|_| ConnectionGrantCommandError::RenewalOutOfBounds)?;
        let latest = add_seconds(&now, 300).ok_or(ConnectionGrantCommandError::RenewalOutOfBounds)?;
        if !timestamp_gt(new_expiry, current_expiry)
            || timestamp_gt(new_expiry, &latest)
            || timestamp_gt(new_expiry, attempt_ends_at)
        {
            return Err(ConnectionGrantCommandError::RenewalOutOfBounds.into());
        }
        self.execute(scope, command_id, command, Some(expected_revision)).await
    }

    pub async fn revoke(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        command: &RevokeConnectionGrant,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        let revocation_reason = validate_revoke_reason(command)?;
        self.require_expected_revision(expected_revision)?;
        self.require_command_scope(scope, command.0.resource_parent.as_option(), command.grant_id())?;
        let grant_id = command.grant_id();
        let history = self.read_history(scope, grant_id).await?;
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        if history.state.terminal_outcome().is_some() {
            return Ok(unchanged(history.stream_revision));
        }
        let authority = self
            .authority
            .authorize_existing(
                scope,
                ConnectionGrantAuthorityRequest::new(ConnectionGrantOperation::Revoke)
                    .with_revocation_reason(revocation_reason),
                grant,
            )
            .await?;
        self.validate_existing(scope, grant, &authority, ConnectionGrantOperation::Revoke)?;
        self.execute(scope, command_id, command, Some(expected_revision)).await
    }

    pub async fn expire(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        command: &ExpireConnectionGrant,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(expected_revision)?;
        self.require_command_scope(scope, command.0.resource_parent.as_option(), command.grant_id())?;
        let grant_id = command.grant_id();
        let history = self.read_history(scope, grant_id).await?;
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        if history.state.terminal_outcome().is_some() {
            return Ok(unchanged(history.stream_revision));
        }
        if timestamp_gt(grant_expiry(grant)?, &self.clock.now()) {
            return Err(ConnectionGrantCommandError::NotYetExpired.into());
        }
        let authority = self
            .authority
            .authorize_existing(
                scope,
                ConnectionGrantAuthorityRequest::new(ConnectionGrantOperation::Expire),
                grant,
            )
            .await?;
        self.validate_existing(scope, grant, &authority, ConnectionGrantOperation::Expire)?;
        self.execute(scope, command_id, command, Some(expected_revision)).await
    }

    pub async fn revoke_orphaned(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        command: &RevokeOrphanedConnectionGrant,
        expected_revision: u64,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(expected_revision)?;
        self.require_command_scope(scope, command.0.resource_parent.as_option(), command.grant_id())?;
        let grant_id = command.grant_id();
        let history = self.read_history(scope, grant_id).await?;
        if let Some(write) = self
            .recover_from_history(scope, &history, command_id, command, Some(expected_revision))
            .await?
        {
            return Ok(write);
        }
        let grant = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        if history.state.terminal_outcome().is_some() {
            return Ok(unchanged(history.stream_revision));
        }
        if grant.lifecycle.as_known() != Some(v1::ConnectionGrantLifecycle::Prepared) {
            return Err(ConnectionGrantCommandError::LifecycleConflict.into());
        }
        let genesis = history
            .genesis_recorded_at
            .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
        if !orphan_timeout_elapsed(genesis, self.orphan_timeout, &self.clock.now()) {
            return Err(ConnectionGrantCommandError::NotOrphaned.into());
        }
        let authority = self
            .authority
            .authorize_existing(
                scope,
                ConnectionGrantAuthorityRequest::new(ConnectionGrantOperation::ReconcileOrphan)
                    .with_revocation_reason(v1::ConnectionGrantRevocationReason::Orphaned),
                grant,
            )
            .await?;
        self.validate_existing(scope, grant, &authority, ConnectionGrantOperation::ReconcileOrphan)?;
        self.execute(scope, command_id, command, Some(expected_revision)).await
    }

    /// Closes every supplied grant of one failed Session attempt.
    ///
    /// Each grant is its own stream, so this is deliberately not an atomic
    /// batch. The returned results preserve per-grant outcomes. Retry the same
    /// base command id and the same grant revisions to recover lost replies.
    pub async fn close_attempt_grants(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        session_id: &SessionId,
        execution_attempt_id: &str,
        reason: AttemptGrantClosureReason,
        grants: &[AttemptGrantClosure],
    ) -> Vec<(String, Result<ConnectionGrantWrite, ConnectionGrantWriteError>)> {
        let mut results = Vec::with_capacity(grants.len());
        for grant in grants {
            let result = self
                .close_attempt_grant(scope, command_id, session_id, execution_attempt_id, reason, grant)
                .await;
            results.push((grant.grant_id.clone(), result));
        }
        results
    }

    async fn close_attempt_grant(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        session_id: &SessionId,
        execution_attempt_id: &str,
        reason: AttemptGrantClosureReason,
        grant: &AttemptGrantClosure,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError> {
        self.require_expected_revision(grant.expected_revision)?;
        let history = self.read_history(scope, &grant.grant_id).await?;
        let current = history.state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
        let terms = current
            .terms
            .as_option()
            .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
        let holder = session_attempt_holder(terms).ok_or(ConnectionGrantCommandError::IdentityMismatch)?;
        if holder.session_id.as_option() != Some(session_id) || holder.execution_attempt_id != execution_attempt_id {
            return Err(ConnectionGrantCommandError::IdentityMismatch.into());
        }
        let mut key =
            Vec::with_capacity(24 + session_id.value.len() + execution_attempt_id.len() + grant.grant_id.len());
        for part in [
            session_id.value.as_bytes(),
            execution_attempt_id.as_bytes(),
            grant.grant_id.as_bytes(),
        ] {
            key.extend_from_slice(&(part.len() as u64).to_be_bytes());
            key.extend_from_slice(part);
        }
        let command_id = CommandId::derive(&command_id.as_uuid(), &key);
        let command = RevokeConnectionGrant(v1::RevokeConnectionGrant {
            grant_id: MessageField::some(types::ConnectionGrantId {
                value: grant.grant_id.clone(),
            }),
            reason: match reason {
                AttemptGrantClosureReason::AttemptEnded => v1::ConnectionGrantRevocationReason::AttemptEnded.into(),
                AttemptGrantClosureReason::ActivationFailed => {
                    v1::ConnectionGrantRevocationReason::ActivationFailed.into()
                }
            },
            resource_parent: MessageField::some(scope.resource_parent.clone()),
        });
        self.revoke(scope, command_id, &command, grant.expected_revision).await
    }

    fn require_command_scope(
        &self,
        scope: &ConnectionGrantScope,
        parent: Option<&types::ProjectResourceParent>,
        grant_id: &str,
    ) -> Result<(), ConnectionGrantWriteError> {
        if grant_id.is_empty() {
            return Err(ConnectionGrantCommandError::Invalid("grant id is empty").into());
        }
        if parent != Some(scope.resource_parent()) {
            return Err(ConnectionGrantCommandError::IdentityMismatch.into());
        }
        Ok(())
    }

    fn require_expected_revision(&self, expected_revision: u64) -> Result<(), ConnectionGrantWriteError> {
        if expected_revision == 0 {
            return Err(ConnectionGrantWriteError::InvalidExpectedRevision);
        }
        Ok(())
    }

    fn validate_terms_for_command(
        &self,
        command: &v1::PrepareConnectionGrant,
    ) -> Result<(), ConnectionGrantWriteError> {
        let parent = command
            .resource_parent
            .as_option()
            .ok_or(ConnectionGrantCommandError::Invalid("resource_parent is missing"))?;
        let terms = command
            .terms
            .as_option()
            .ok_or(ConnectionGrantCommandError::Invalid("terms are missing"))?;
        validate_session_terms(terms, parent).map_err(ConnectionGrantWriteError::Command)
    }

    fn validate_workload_terms_for_command(
        &self,
        command: &v1::PrepareConnectionGrant,
    ) -> Result<(), ConnectionGrantWriteError> {
        let parent = command
            .resource_parent
            .as_option()
            .ok_or(ConnectionGrantCommandError::Invalid("resource_parent is missing"))?;
        let terms = command
            .terms
            .as_option()
            .ok_or(ConnectionGrantCommandError::Invalid("terms are missing"))?;
        validate_workload_terms(terms, parent).map_err(ConnectionGrantWriteError::Command)
    }

    fn validate_prepare(
        &self,
        scope: &ConnectionGrantScope,
        command: &v1::PrepareConnectionGrant,
        authority: &AuthoritativeConnectionGrant,
    ) -> Result<(), ConnectionGrantWriteError> {
        let terms = command
            .terms
            .as_option()
            .ok_or(ConnectionGrantCommandError::Invalid("terms are missing"))?;
        self.validate_common(scope, terms, authority)?;
        let now = self.clock.now();
        let (_, attempt_ends_at) = require_ready_attempt_fields(terms, authority, &now)?;
        let expires_at = terms
            .expires_at
            .as_option()
            .ok_or(ConnectionGrantCommandError::Invalid("expires_at is missing"))?;
        let latest = add_seconds(&now, 300).ok_or(ConnectionGrantCommandError::IssuanceRefused)?;
        if !timestamp_gt(expires_at, &now)
            || timestamp_gt(expires_at, &latest)
            || timestamp_gt(expires_at, attempt_ends_at)
        {
            return Err(ConnectionGrantCommandError::IssuanceRefused.into());
        }
        Ok(())
    }

    fn validate_existing(
        &self,
        scope: &ConnectionGrantScope,
        grant: &state_v1::ConnectionGrant,
        authority: &AuthoritativeConnectionGrant,
        operation: ConnectionGrantOperation,
    ) -> Result<(), ConnectionGrantWriteError> {
        let terms = grant
            .terms
            .as_option()
            .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
        self.validate_common(scope, terms, authority)?;
        if let Some(attempt) = authority.active_attempt() {
            let holder =
                session_attempt_holder(terms).ok_or(ConnectionGrantWriteError::AuthorityMismatch("grant holder"))?;
            if attempt.execution_attempt_id() != holder.execution_attempt_id
                || holder.plan_digest.as_option() != Some(attempt.plan_digest())
            {
                return Err(ConnectionGrantWriteError::AuthorityMismatch(
                    "active attempt does not match the grant terms",
                ));
            }
        }
        if matches!(
            operation,
            ConnectionGrantOperation::Prepare | ConnectionGrantOperation::Activate | ConnectionGrantOperation::Renew
        ) {
            let now = self.clock.now();
            require_ready_attempt_fields(terms, authority, &now)?;
        }
        Ok(())
    }

    fn validate_common(
        &self,
        scope: &ConnectionGrantScope,
        terms: &v1::ConnectionGrantTerms,
        authority: &AuthoritativeConnectionGrant,
    ) -> Result<(), ConnectionGrantWriteError> {
        if authority.tenant_id() != scope.tenant_id() {
            return Err(ConnectionGrantWriteError::AuthorityMismatch("tenant"));
        }
        if authority.resource_parent() != scope.resource_parent() {
            return Err(ConnectionGrantWriteError::AuthorityMismatch("Session project"));
        }
        if terms.resource_parent.as_option() != Some(scope.resource_parent()) {
            return Err(ConnectionGrantWriteError::AuthorityMismatch(
                "grant terms Session project",
            ));
        }
        let holder =
            session_attempt_holder(terms).ok_or(ConnectionGrantWriteError::AuthorityMismatch("grant holder"))?;
        if holder.session_id.as_option() != Some(authority.session_id()) {
            return Err(ConnectionGrantWriteError::AuthorityMismatch("Session id"));
        }
        if holder.agent_revision_ref.as_option() != Some(authority.agent_revision_ref()) {
            return Err(ConnectionGrantWriteError::AuthorityMismatch("AgentRevision"));
        }
        if holder.plan_digest.as_option() != Some(authority.plan_digest()) {
            return Err(ConnectionGrantWriteError::AuthorityMismatch("plan digest"));
        }
        validate_terms_match_resolved_use(terms, authority.resolved_use())?;
        Ok(())
    }

    fn require_workload_facts_scope(
        &self,
        scope: &ConnectionGrantScope,
        facts: &WorkloadGrantFacts,
    ) -> Result<(), ConnectionGrantWriteError> {
        if facts.tenant_id != scope.tenant_id().as_str() {
            return Err(ConnectionGrantWriteError::AuthorityMismatch("tenant"));
        }
        if &facts.resource_parent != scope.resource_parent() {
            return Err(ConnectionGrantWriteError::AuthorityMismatch("custody project"));
        }
        Ok(())
    }

    fn store(
        &self,
        parent: &types::ProjectResourceParent,
    ) -> Result<JetStreamStore<ConnectionGrantSubjects>, ConnectionGrantWriteError> {
        let resolver = ConnectionGrantSubjects::new(self.prefix.clone(), parent)?;
        Ok(
            JetStreamStore::builder(self.js.clone(), self.events_stream.clone(), self.snapshots.clone())
                .with_subject_resolver(resolver),
        )
    }

    async fn read_history(
        &self,
        scope: &ConnectionGrantScope,
        grant_id: &str,
    ) -> Result<ConnectionGrantHistory, ConnectionGrantWriteError> {
        let store = self.store(scope.resource_parent())?;
        let response = store
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: grant_id,
                    from: ReadFrom::Beginning,
                },
                self.max_events.saturating_add(1),
            )
            .await?;
        if response.events.len() as u64 > self.max_events {
            return Err(ConnectionGrantWriteError::TooManyEvents);
        }
        let mut previous_position = 0;
        for event in &response.events {
            let position = event.stream_position.as_u64();
            if event.stream_id != grant_id || position <= previous_position {
                return Err(ConnectionGrantWriteError::StreamIdentityMismatch);
            }
            previous_position = position;
        }
        let state = replay(&response.events)?;
        let revision = response.current_position.map(|position| position.as_u64()).unwrap_or(0);
        if revision != previous_position {
            return Err(ConnectionGrantWriteError::StreamIdentityMismatch);
        }
        if let Some(grant) = state.present()
            && (grant.grant_id.as_option().map(|id| id.value.as_str()) != Some(grant_id)
                || grant.resource_parent.as_option() != Some(scope.resource_parent()))
        {
            return Err(ConnectionGrantWriteError::StreamIdentityMismatch);
        }
        let genesis_recorded_at = response.events.first().map(|event| {
            (
                event.recorded_at.timestamp(),
                event.recorded_at.timestamp_subsec_nanos(),
            )
        });
        Ok(ConnectionGrantHistory {
            state,
            stream_revision: revision,
            genesis_recorded_at,
            events: response.events,
        })
    }

    async fn execute<C>(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        command: &C,
        expected_revision: Option<u64>,
    ) -> Result<ConnectionGrantWrite, ConnectionGrantWriteError>
    where
        C: Decider<
                StreamId = str,
                State = ConnectionGrantState,
                Event = ConnectionGrantEvent,
                DecideError = ConnectionGrantCommandError,
            > + Sync,
    {
        let store = self.store(scope.resource_parent())?;
        let scoped_command_id = self.scoped_command_id(scope, command_id, command.stream_id());
        let mut execution = CommandExecution::new(&store, command).with_command_id(scoped_command_id);
        if let Some(expected_revision) = expected_revision {
            let expected = StreamPosition::try_new(expected_revision)
                .map_err(|_| ConnectionGrantWriteError::InvalidExpectedRevision)?;
            execution = execution.with_expected_revision(expected);
        }
        if self.max_events > 0 {
            let limit = ReplayLimit::try_new(self.max_events)
                .map_err(|_| ConnectionGrantWriteError::InvalidConfiguration("max events must be positive"))?;
            execution = execution.with_replay_limit(limit);
        }
        match execution.execute().await {
            Ok(result) => Ok(ConnectionGrantWrite {
                stream_revision: result.stream_position.as_u64(),
                event_id: Some(scoped_command_id.event_id(0)),
                outcome: ConnectionGrantWriteOutcome::Appended,
            }),
            Err(error) => {
                if let Some(write) = self
                    .recover_command(scope, command_id, command, expected_revision)
                    .await?
                {
                    return Ok(write);
                }
                Err(match error {
                    trogon_decider_runtime::CommandError::AlreadyTerminal(_) => {
                        ConnectionGrantWriteError::Command(ConnectionGrantCommandError::LifecycleConflict)
                    }
                    trogon_decider_runtime::CommandError::Decide(error) => ConnectionGrantWriteError::Command(error),
                    trogon_decider_runtime::CommandError::Append(
                        JetStreamStoreError::OptimisticConcurrencyConflict(_),
                    )
                    | trogon_decider_runtime::CommandError::PreconditionConflict(_) => {
                        ConnectionGrantWriteError::RevisionConflict
                    }
                    other => ConnectionGrantWriteError::Execute(Box::new(other)),
                })
            }
        }
    }

    async fn recover_command<C>(
        &self,
        scope: &ConnectionGrantScope,
        command_id: CommandId,
        command: &C,
        expected_revision: Option<u64>,
    ) -> Result<Option<ConnectionGrantWrite>, ConnectionGrantWriteError>
    where
        C: Decider<
                StreamId = str,
                State = ConnectionGrantState,
                Event = ConnectionGrantEvent,
                DecideError = ConnectionGrantCommandError,
            > + Sync,
    {
        let history = self.read_history(scope, command.stream_id()).await?;
        self.recover_from_history(scope, &history, command_id, command, expected_revision)
            .await
    }

    async fn recover_from_history<C>(
        &self,
        scope: &ConnectionGrantScope,
        history: &ConnectionGrantHistory,
        command_id: CommandId,
        command: &C,
        expected_revision: Option<u64>,
    ) -> Result<Option<ConnectionGrantWrite>, ConnectionGrantWriteError>
    where
        C: Decider<
                StreamId = str,
                State = ConnectionGrantState,
                Event = ConnectionGrantEvent,
                DecideError = ConnectionGrantCommandError,
            > + Sync,
    {
        let scoped_command_id = self.scoped_command_id(scope, command_id, command.stream_id());
        let event_id = scoped_command_id.event_id(0);
        let matches = history
            .events
            .iter()
            .enumerate()
            .filter(|(_, event)| event.event.id == event_id)
            .collect::<Vec<_>>();
        let [(index, recorded)] = matches.as_slice() else {
            return if matches.is_empty() {
                Ok(None)
            } else {
                Err(ConnectionGrantWriteError::CommandIdConflict)
            };
        };
        let preceding_revision = index
            .checked_sub(1)
            .and_then(|index| history.events.get(index))
            .map(|event| event.stream_position.as_u64());
        if preceding_revision != expected_revision {
            return Err(ConnectionGrantWriteError::CommandIdConflict);
        }
        let before = replay(&history.events[..*index])?;
        let expected = decided_event(&before, command)?;
        let event_type = expected.event_type()?;
        let content = expected.encode()?;
        if recorded.event.r#type != event_type || recorded.event.content != content {
            return Err(ConnectionGrantWriteError::CommandIdConflict);
        }
        Ok(Some(ConnectionGrantWrite {
            stream_revision: recorded.stream_position.as_u64(),
            event_id: Some(event_id),
            outcome: ConnectionGrantWriteOutcome::Appended,
        }))
    }

    fn scoped_command_id(&self, scope: &ConnectionGrantScope, command_id: CommandId, grant_id: &str) -> CommandId {
        let command_scope = scope_project_id(scope);
        derive_scoped_id(
            command_id,
            scope.tenant_id.as_str().as_bytes(),
            command_scope.as_bytes(),
            grant_id.as_bytes(),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrepareConnectionGrant(pub v1::PrepareConnectionGrant);

#[derive(Clone, Debug, PartialEq)]
pub struct ActivateConnectionGrant(pub v1::ActivateConnectionGrant);

#[derive(Clone, Debug, PartialEq)]
pub struct RenewConnectionGrant(pub v1::RenewConnectionGrant);

#[derive(Clone, Debug, PartialEq)]
pub struct RevokeConnectionGrant(pub v1::RevokeConnectionGrant);

#[derive(Clone, Debug, PartialEq)]
pub struct ExpireConnectionGrant(pub v1::ExpireConnectionGrant);

#[derive(Clone, Debug, PartialEq)]
pub struct RevokeOrphanedConnectionGrant(pub v1::RevokeOrphanedConnectionGrant);

impl PrepareConnectionGrant {
    pub fn grant_id(&self) -> &str {
        self.0
            .grant_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }
}

impl ActivateConnectionGrant {
    pub fn grant_id(&self) -> &str {
        self.0
            .grant_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }
}

impl RenewConnectionGrant {
    pub fn grant_id(&self) -> &str {
        self.0
            .grant_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }
}

impl RevokeConnectionGrant {
    pub fn grant_id(&self) -> &str {
        self.0
            .grant_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }
}

impl ExpireConnectionGrant {
    pub fn grant_id(&self) -> &str {
        self.0
            .grant_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }
}

impl RevokeOrphanedConnectionGrant {
    pub fn grant_id(&self) -> &str {
        self.0
            .grant_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }
}

macro_rules! transition_decider {
    ($command:ty, $precondition:expr, $decide:expr) => {
        impl Decider for $command {
            type StreamId = str;
            type State = ConnectionGrantState;
            type Event = ConnectionGrantEvent;
            type DecideError = ConnectionGrantCommandError;

            const WRITE_PRECONDITION: WritePrecondition = $precondition;

            fn stream_id(&self) -> &Self::StreamId {
                self.grant_id()
            }

            fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
                $decide(state.into_state(), command)
            }
        }
    };
}

impl Decider for PrepareConnectionGrant {
    type StreamId = str;
    type State = ConnectionGrantState;
    type Event = ConnectionGrantEvent;
    type DecideError = ConnectionGrantCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        self.grant_id()
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(ConnectionGrantCommandError::AlreadyExists);
        }
        let grant_id = command
            .0
            .grant_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or(ConnectionGrantCommandError::Invalid("grant id is missing"))?;
        let parent = command
            .0
            .resource_parent
            .as_option()
            .filter(|parent| {
                parent
                    .project_id
                    .as_option()
                    .is_some_and(|project| !project.value.is_empty())
            })
            .ok_or(ConnectionGrantCommandError::Invalid("resource parent is missing"))?;
        let terms = command
            .0
            .terms
            .as_option()
            .ok_or(ConnectionGrantCommandError::Invalid("terms are missing"))?;
        validate_terms(terms, parent)?;
        Ok(Decision::event(ConnectionGrantEvent(v1::ConnectionGrantEvent {
            event: Some(v1::connection_grant_event::Event::Prepared(Box::new(
                v1::ConnectionGrantPrepared {
                    grant_id: MessageField::some(grant_id.clone()),
                    terms: MessageField::some(terms.clone()),
                    resource_parent: MessageField::some(parent.clone()),
                },
            ))),
        })))
    }
}

transition_decider!(
    ActivateConnectionGrant,
    WritePrecondition::StreamUnchanged,
    decide_activate
);
transition_decider!(RenewConnectionGrant, WritePrecondition::StreamUnchanged, decide_renew);
transition_decider!(RevokeConnectionGrant, WritePrecondition::StreamUnchanged, decide_revoke);
transition_decider!(ExpireConnectionGrant, WritePrecondition::StreamUnchanged, decide_expire);
transition_decider!(
    RevokeOrphanedConnectionGrant,
    WritePrecondition::StreamUnchanged,
    decide_revoke_orphaned
);

impl EventIdentity for ConnectionGrantEvent {}

fn decide_activate(
    state: &ConnectionGrantState,
    command: &ActivateConnectionGrant,
) -> Result<Decision<ActivateConnectionGrant>, ConnectionGrantCommandError> {
    let grant = current_grant(state, command.grant_id(), command.0.resource_parent.as_option())?;
    if grant.lifecycle.as_known() != Some(v1::ConnectionGrantLifecycle::Prepared) {
        return Err(ConnectionGrantCommandError::LifecycleConflict);
    }
    let terms = grant
        .terms
        .as_option()
        .ok_or(ConnectionGrantCommandError::LifecycleConflict)?;
    validate_mcp_binding_mode(terms)?;
    Ok(Decision::event(ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Activated(Box::new(
            v1::ConnectionGrantActivated {
                grant_id: command.0.grant_id.clone(),
                resource_parent: command.0.resource_parent.clone(),
            },
        ))),
    })))
}

fn decide_renew(
    state: &ConnectionGrantState,
    command: &RenewConnectionGrant,
) -> Result<Decision<RenewConnectionGrant>, ConnectionGrantCommandError> {
    let grant = current_grant(state, command.grant_id(), command.0.resource_parent.as_option())?;
    if grant.lifecycle.as_known() != Some(v1::ConnectionGrantLifecycle::Activated) {
        return Err(ConnectionGrantCommandError::LifecycleConflict);
    }
    let terms = grant
        .terms
        .as_option()
        .ok_or(ConnectionGrantCommandError::LifecycleConflict)?;
    validate_mcp_binding_mode(terms)?;
    let expires_at = command
        .0
        .expires_at
        .as_option()
        .ok_or(ConnectionGrantCommandError::Invalid("expires_at is missing"))?;
    require_timestamp(expires_at, "renewed expiry").map_err(|_| ConnectionGrantCommandError::RenewalOutOfBounds)?;
    let current_expiry = grant_expiry(grant).map_err(|_| ConnectionGrantCommandError::LifecycleConflict)?;
    if !timestamp_gt(expires_at, current_expiry) {
        return Err(ConnectionGrantCommandError::RenewalOutOfBounds);
    }
    Ok(Decision::event(ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Renewed(Box::new(
            v1::ConnectionGrantRenewed {
                grant_id: command.0.grant_id.clone(),
                expires_at: MessageField::some(expires_at.clone()),
                resource_parent: command.0.resource_parent.clone(),
            },
        ))),
    })))
}

fn decide_revoke(
    state: &ConnectionGrantState,
    command: &RevokeConnectionGrant,
) -> Result<Decision<RevokeConnectionGrant>, ConnectionGrantCommandError> {
    let grant = current_grant(state, command.grant_id(), command.0.resource_parent.as_option())?;
    if !matches!(
        grant.lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Prepared | v1::ConnectionGrantLifecycle::Activated)
    ) {
        return Err(ConnectionGrantCommandError::LifecycleConflict);
    }
    let reason = validate_revoke_reason(command)?;
    Ok(Decision::event(ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Revoked(Box::new(
            v1::ConnectionGrantRevoked {
                grant_id: command.0.grant_id.clone(),
                reason: reason.into(),
                resource_parent: command.0.resource_parent.clone(),
            },
        ))),
    })))
}

fn validate_revoke_reason(
    command: &RevokeConnectionGrant,
) -> Result<v1::ConnectionGrantRevocationReason, ConnectionGrantCommandError> {
    command
        .0
        .reason
        .as_known()
        .filter(|reason| {
            !matches!(
                *reason,
                v1::ConnectionGrantRevocationReason::Unspecified | v1::ConnectionGrantRevocationReason::Orphaned
            )
        })
        .ok_or(ConnectionGrantCommandError::Invalid("revocation reason is invalid"))
}

fn decide_expire(
    state: &ConnectionGrantState,
    command: &ExpireConnectionGrant,
) -> Result<Decision<ExpireConnectionGrant>, ConnectionGrantCommandError> {
    let grant = current_grant(state, command.grant_id(), command.0.resource_parent.as_option())?;
    if !matches!(
        grant.lifecycle.as_known(),
        Some(v1::ConnectionGrantLifecycle::Prepared | v1::ConnectionGrantLifecycle::Activated)
    ) {
        return Err(ConnectionGrantCommandError::LifecycleConflict);
    }
    Ok(Decision::event(ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Expired(Box::new(
            v1::ConnectionGrantExpired {
                grant_id: command.0.grant_id.clone(),
                resource_parent: command.0.resource_parent.clone(),
            },
        ))),
    })))
}

fn decide_revoke_orphaned(
    state: &ConnectionGrantState,
    command: &RevokeOrphanedConnectionGrant,
) -> Result<Decision<RevokeOrphanedConnectionGrant>, ConnectionGrantCommandError> {
    let grant = current_grant(state, command.grant_id(), command.0.resource_parent.as_option())?;
    if grant.lifecycle.as_known() != Some(v1::ConnectionGrantLifecycle::Prepared) {
        return Err(ConnectionGrantCommandError::LifecycleConflict);
    }
    Ok(Decision::event(ConnectionGrantEvent(v1::ConnectionGrantEvent {
        event: Some(v1::connection_grant_event::Event::Revoked(Box::new(
            v1::ConnectionGrantRevoked {
                grant_id: command.0.grant_id.clone(),
                reason: v1::ConnectionGrantRevocationReason::Orphaned.into(),
                resource_parent: command.0.resource_parent.clone(),
            },
        ))),
    })))
}

fn current_grant<'a>(
    state: &'a ConnectionGrantState,
    grant_id: &str,
    parent: Option<&types::ProjectResourceParent>,
) -> Result<&'a state_v1::ConnectionGrant, ConnectionGrantCommandError> {
    let grant = state.present().ok_or(ConnectionGrantCommandError::NotFound)?;
    if grant.grant_id.as_option().map(|id| id.value.as_str()) != Some(grant_id)
        || grant.resource_parent.as_option() != parent
    {
        return Err(ConnectionGrantCommandError::IdentityMismatch);
    }
    Ok(grant)
}

fn validate_terms(
    terms: &v1::ConnectionGrantTerms,
    parent: &types::ProjectResourceParent,
) -> Result<(), ConnectionGrantCommandError> {
    if terms.resource_parent.as_option() != Some(parent) {
        return Err(ConnectionGrantCommandError::IdentityMismatch);
    }
    match terms.holder.as_ref() {
        Some(v1::connection_grant_terms::Holder::SessionAttempt(holder)) => {
            validate_session_holder(holder)?;
        }
        Some(v1::connection_grant_terms::Holder::Workload(holder)) => {
            validate_workload_holder(terms, holder)?;
        }
        None => return Err(ConnectionGrantCommandError::Invalid("grant holder is missing")),
    }
    validate_common_terms(terms)
}

fn validate_session_terms(
    terms: &v1::ConnectionGrantTerms,
    parent: &types::ProjectResourceParent,
) -> Result<(), ConnectionGrantCommandError> {
    if terms.resource_parent.as_option() != Some(parent) {
        return Err(ConnectionGrantCommandError::IdentityMismatch);
    }
    let holder = session_attempt_holder(terms).ok_or(ConnectionGrantCommandError::Invalid(
        "workload grants are not issued by Session admission",
    ))?;
    validate_session_holder(holder)?;
    validate_common_terms(terms)
}

fn validate_session_holder(holder: &v1::SessionAttemptHolder) -> Result<(), ConnectionGrantCommandError> {
    if holder
        .session_id
        .as_option()
        .is_none_or(|session| session.value.is_empty())
        || holder.execution_attempt_id.is_empty()
    {
        return Err(ConnectionGrantCommandError::Invalid("Session or attempt is missing"));
    }
    let agent = holder
        .agent_revision_ref
        .as_option()
        .ok_or(ConnectionGrantCommandError::Invalid("AgentRevision is missing"))?;
    validate_agent_revision_ref(agent).map_err(|_| ConnectionGrantCommandError::Invalid("AgentRevision is invalid"))?;
    let plan_digest = holder
        .plan_digest
        .as_option()
        .ok_or(ConnectionGrantCommandError::Invalid("plan digest is missing"))?;
    require_digest(plan_digest, "plan digest")
        .map_err(|_| ConnectionGrantCommandError::Invalid("plan digest is invalid"))?;
    Ok(())
}

fn validate_workload_terms(
    terms: &v1::ConnectionGrantTerms,
    parent: &types::ProjectResourceParent,
) -> Result<(), ConnectionGrantCommandError> {
    if terms.resource_parent.as_option() != Some(parent) {
        return Err(ConnectionGrantCommandError::IdentityMismatch);
    }
    let holder =
        workload::workload_holder(terms).ok_or(ConnectionGrantCommandError::Invalid("grant is not workload-held"))?;
    validate_workload_holder(terms, holder)?;
    validate_common_terms(terms)
}

fn validate_workload_holder(
    terms: &v1::ConnectionGrantTerms,
    holder: &v1::WorkloadHolder,
) -> Result<(), ConnectionGrantCommandError> {
    let principal = holder
        .principal
        .as_option()
        .ok_or(ConnectionGrantCommandError::Invalid("workload principal is missing"))?;
    if workload::valid_model_grant_terms(terms) {
        return Ok(());
    }
    if principal.spiffe_id.is_empty()
        || principal.tenant.is_empty()
        || principal.project.is_empty()
        || principal.role.as_known() != Some(WorkloadRole::Files)
        || principal.application_id.is_some()
    {
        return Err(ConnectionGrantCommandError::Invalid("workload principal is invalid"));
    }
    if holder.purpose.as_known() != Some(WorkloadPurpose::FileImport) {
        return Err(ConnectionGrantCommandError::Invalid("workload purpose is invalid"));
    }
    let credential_role = terms
        .proxy_binding
        .as_option()
        .and_then(|binding| binding.credential_role.as_option());
    if credential_role.is_some_and(|role| role.value.is_empty()) {
        return Err(ConnectionGrantCommandError::Invalid("credential role is invalid"));
    }
    if holder.provider_account.is_set() != credential_role.is_some() {
        return Err(ConnectionGrantCommandError::Invalid(
            "provider account does not match the binding's credential role",
        ));
    }
    if let Some(account) = holder.provider_account.as_option()
        && !workload::provider_account_ref_is_valid(account)
    {
        return Err(ConnectionGrantCommandError::Invalid("provider account is invalid"));
    }
    Ok(())
}

fn validate_common_terms(terms: &v1::ConnectionGrantTerms) -> Result<(), ConnectionGrantCommandError> {
    let connection = terms
        .connection_ref
        .as_option()
        .ok_or(ConnectionGrantCommandError::Invalid("connection reference is missing"))?;
    validate_connection_ref(connection)
        .map_err(|_| ConnectionGrantCommandError::Invalid("connection reference is invalid"))?;
    if terms.authorization_generation == 0 {
        return Err(ConnectionGrantCommandError::Invalid("authorization generation is zero"));
    }
    if terms.authority_ceiling.is_unset() {
        return Err(ConnectionGrantCommandError::Invalid("authority ceiling is missing"));
    }
    let mode = terms
        .mode
        .as_known()
        .filter(|mode| *mode != ConnectionUseMode::Unspecified)
        .ok_or(ConnectionGrantCommandError::Invalid("mode is invalid"))?;
    let audience = terms
        .audience
        .as_known()
        .filter(|audience| *audience != v1::ConnectionGrantAudience::Unspecified)
        .ok_or(ConnectionGrantCommandError::Invalid("audience is invalid"))?;
    if !audience_matches(mode, audience) {
        return Err(ConnectionGrantCommandError::Invalid("audience does not match mode"));
    }
    let permit = terms
        .admitting_permit_ref
        .as_option()
        .ok_or(ConnectionGrantCommandError::Invalid("admitting permit is missing"))?;
    validate_permit_ref(permit)?;
    let key = terms
        .confirmation_key_thumbprint
        .as_option()
        .ok_or(ConnectionGrantCommandError::Invalid(
            "confirmation key thumbprint is missing",
        ))?;
    require_digest(key, "confirmation key thumbprint")
        .map_err(|_| ConnectionGrantCommandError::Invalid("confirmation key thumbprint is invalid"))?;
    let expires_at = terms
        .expires_at
        .as_option()
        .ok_or(ConnectionGrantCommandError::Invalid("expires_at is missing"))?;
    require_timestamp(expires_at, "grant expiry")
        .map_err(|_| ConnectionGrantCommandError::Invalid("grant expiry is invalid"))?;
    validate_proxy_binding_for_mode(terms.proxy_binding.as_option(), mode)?;
    if terms.proxy_binding.transport_profile.as_known() == Some(types::HttpTransportProfile::ModelSseHttpsV1)
        && !matches!(
            terms.holder,
            Some(v1::connection_grant_terms::Holder::SessionAttempt(_))
        )
        && !workload::valid_model_grant_terms(terms)
    {
        return Err(ConnectionGrantCommandError::Invalid(
            "model streaming requires a Session attempt or LLM Gateway grant",
        ));
    }
    validate_mcp_binding_mode(terms)
}

fn validate_mcp_binding_mode(terms: &v1::ConnectionGrantTerms) -> Result<(), ConnectionGrantCommandError> {
    if terms.mcp_binding.is_set() != (terms.mode.as_known() == Some(ConnectionUseMode::McpSession)) {
        return Err(ConnectionGrantCommandError::Invalid(
            "MCP binding does not match grant mode",
        ));
    }
    Ok(())
}

fn session_attempt_holder(terms: &v1::ConnectionGrantTerms) -> Option<&v1::SessionAttemptHolder> {
    match terms.holder.as_ref() {
        Some(v1::connection_grant_terms::Holder::SessionAttempt(holder)) => Some(holder),
        _ => None,
    }
}

fn validate_terms_match_resolved_use(
    terms: &v1::ConnectionGrantTerms,
    resolved: &ResolvedConnectionUse,
) -> Result<(), ConnectionGrantWriteError> {
    if terms.connection_ref.as_option() != resolved.connection_ref.as_option()
        || terms.authorization_generation != resolved.authorization_generation
        || terms.authority_ceiling.as_option() != resolved.authority_ceiling.as_option()
        || terms.mode != resolved.mode
        || terms.admitting_permit_ref.as_option() != resolved.admitting_permit_ref.as_option()
        || terms.proxy_binding.as_option() != resolved.proxy_binding.as_option()
        || terms.mcp_binding.as_option() != resolved.mcp_binding.as_option()
    {
        return Err(ConnectionGrantWriteError::AuthorityMismatch("ResolvedConnectionUse"));
    }
    Ok(())
}

fn validate_agent_revision_ref(agent: &AgentRevisionRef) -> Result<(), ConnectionGrantAuthorityDataError> {
    if agent.agent_id.is_empty() || agent.revision_number == 0 || agent.configuration.is_unset() {
        return Err(ConnectionGrantAuthorityDataError::Invalid("AgentRevisionRef"));
    }
    Ok(())
}

fn validate_connection_ref(connection: &types::ConnectionRef) -> Result<(), ConnectionGrantAuthorityDataError> {
    if connection
        .connection_id
        .as_option()
        .is_none_or(|id| id.value.is_empty())
        || connection
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .is_none_or(|project| project.value.is_empty())
    {
        return Err(ConnectionGrantAuthorityDataError::Invalid("ConnectionRef"));
    }
    require_digest(
        connection
            .configuration_digest
            .as_option()
            .ok_or(ConnectionGrantAuthorityDataError::Invalid(
                "connection configuration digest is missing",
            ))?,
        "connection configuration digest",
    )?;
    let release = connection
        .connector_release_ref
        .as_option()
        .ok_or(ConnectionGrantAuthorityDataError::Invalid(
            "connector release reference is missing",
        ))?;
    if release.release_id.as_option().is_none_or(|id| id.value.is_empty())
        || release
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option())
            .is_none_or(|id| id.value.is_empty())
    {
        return Err(ConnectionGrantAuthorityDataError::Invalid(
            "connector release reference",
        ));
    }
    require_digest(
        release
            .definition_digest
            .as_option()
            .ok_or(ConnectionGrantAuthorityDataError::Invalid(
                "connector release digest is missing",
            ))?,
        "connector release digest",
    )?;
    Ok(())
}

fn validate_resolved_use(use_: &ResolvedConnectionUse) -> Result<(), ConnectionGrantAuthorityDataError> {
    if use_.binding_name.is_empty() {
        return Err(ConnectionGrantAuthorityDataError::Invalid("binding name"));
    }
    let connection = use_
        .connection_ref
        .as_option()
        .ok_or(ConnectionGrantAuthorityDataError::Invalid(
            "connection reference is missing",
        ))?;
    validate_connection_ref(connection)?;
    if use_.authorization_generation == 0 || use_.authority_ceiling.is_unset() {
        return Err(ConnectionGrantAuthorityDataError::Invalid("resolved use authority"));
    }
    let mode = use_
        .mode
        .as_known()
        .filter(|mode| *mode != ConnectionUseMode::Unspecified)
        .ok_or(ConnectionGrantAuthorityDataError::Invalid("resolved use mode"))?;
    validate_permit_ref(
        use_.admitting_permit_ref
            .as_option()
            .ok_or(ConnectionGrantAuthorityDataError::Invalid(
                "admitting permit is missing",
            ))?,
    )
    .map_err(|_| ConnectionGrantAuthorityDataError::Invalid("admitting permit"))?;
    validate_proxy_binding_for_mode(use_.proxy_binding.as_option(), mode)
        .map_err(|_| ConnectionGrantAuthorityDataError::Invalid("resolved use proxy binding"))?;
    Ok(())
}

fn validate_permit_ref(
    permit: &trogonai_proto::policy::subjects::v1alpha1::PolicyRuleRef,
) -> Result<(), ConnectionGrantCommandError> {
    if permit.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission)
        || permit.subject.is_unset()
        || permit.stream_revision == 0
    {
        return Err(ConnectionGrantCommandError::Invalid("admitting permit is invalid"));
    }
    Ok(())
}

fn validate_proxy_binding_for_mode(
    binding: Option<&types::ProxyBinding>,
    mode: ConnectionUseMode,
) -> Result<(), ConnectionGrantCommandError> {
    match (mode, binding) {
        (ConnectionUseMode::HttpProxy, Some(binding)) => {
            if binding.binding_id.as_option().is_none_or(|id| id.value.is_empty())
                || binding.relay_origin.is_empty()
                || binding
                    .upstream
                    .as_option()
                    .is_none_or(|upstream| upstream.host.is_empty() || upstream.port == 0)
                || binding
                    .api_destination_id
                    .as_option()
                    .is_none_or(|id| id.value.is_empty())
                || !matches!(
                    binding.transport_profile.as_known(),
                    Some(
                        types::HttpTransportProfile::FiniteBufferedHttpsV1
                            | types::HttpTransportProfile::ModelSseHttpsV1
                    )
                )
            {
                return Err(ConnectionGrantCommandError::Invalid("proxy binding is invalid"));
            }
            Ok(())
        }
        (ConnectionUseMode::HttpProxy, None) => Err(ConnectionGrantCommandError::Invalid(
            "HTTP proxy grant is missing its proxy binding",
        )),
        (_, Some(_)) => Err(ConnectionGrantCommandError::Invalid(
            "only HTTP proxy grants may carry a proxy binding",
        )),
        (_, None) => Ok(()),
    }
}

fn audience_matches(mode: ConnectionUseMode, audience: v1::ConnectionGrantAudience) -> bool {
    matches!(
        (mode, audience),
        (ConnectionUseMode::HttpProxy, v1::ConnectionGrantAudience::HttpProxy)
            | (ConnectionUseMode::McpSession, v1::ConnectionGrantAudience::McpExecutor)
            | (
                ConnectionUseMode::TokenIssuance,
                v1::ConnectionGrantAudience::TrustedAdapter
            )
    )
}

fn require_ready_attempt<'a>(
    grant: &state_v1::ConnectionGrant,
    authority: &'a AuthoritativeConnectionGrant,
    now: &Timestamp,
) -> Result<(&'a AuthoritativeExecutionAttempt, &'a Timestamp), ConnectionGrantWriteError> {
    let terms = grant
        .terms
        .as_option()
        .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)?;
    require_ready_attempt_fields(terms, authority, now)
}

fn require_ready_attempt_fields<'a>(
    terms: &v1::ConnectionGrantTerms,
    authority: &'a AuthoritativeConnectionGrant,
    now: &Timestamp,
) -> Result<(&'a AuthoritativeExecutionAttempt, &'a Timestamp), ConnectionGrantWriteError> {
    let attempt = authority
        .active_attempt()
        .ok_or(ConnectionGrantCommandError::IssuanceRefused)?;
    let holder = session_attempt_holder(terms).ok_or(ConnectionGrantCommandError::IssuanceRefused)?;
    if attempt.execution_attempt_id() != holder.execution_attempt_id
        || holder.plan_digest.as_option() != Some(attempt.plan_digest())
    {
        return Err(ConnectionGrantCommandError::IssuanceRefused.into());
    }
    let AuthoritativeAttemptReadiness::Ready {
        attested_confirmation_key_thumbprint,
        attempt_ends_at,
    } = attempt.readiness()
    else {
        return Err(ConnectionGrantCommandError::IssuanceRefused.into());
    };
    if terms.confirmation_key_thumbprint.as_option() != Some(attested_confirmation_key_thumbprint)
        || !timestamp_gt(attempt_ends_at, now)
    {
        return Err(ConnectionGrantCommandError::IssuanceRefused.into());
    }
    Ok((attempt, attempt_ends_at))
}

fn recorded_prepared_terms(
    history: &ConnectionGrantHistory,
) -> Result<Option<v1::ConnectionGrantTerms>, ConnectionGrantWriteError> {
    for event in &history.events {
        let EventDecodeOutcome::Decoded(event) = event.decode::<ConnectionGrantEvent>()? else {
            continue;
        };
        if let Some(v1::connection_grant_event::Event::Prepared(prepared)) = event.0.event {
            return Ok(prepared.terms.as_option().cloned());
        }
    }
    Ok(None)
}

fn replay(events: &[StreamEvent]) -> Result<ConnectionGrantState, ConnectionGrantWriteError> {
    let mut state = ConnectionGrantState::default();
    for event in events {
        let EventDecodeOutcome::Decoded(event) = event.decode::<ConnectionGrantEvent>()? else {
            return Err(ConnectionGrantWriteError::UnknownEvent);
        };
        state = state.evolve(&event)?;
    }
    Ok(state)
}

#[allow(
    clippy::disallowed_methods,
    reason = "stable-id recovery must re-decide the recorded prefix"
)]
fn decided_event<C>(
    state: &ConnectionGrantState,
    command: &C,
) -> Result<ConnectionGrantEvent, ConnectionGrantWriteError>
where
    C: Decider<State = ConnectionGrantState, Event = ConnectionGrantEvent, DecideError = ConnectionGrantCommandError>,
{
    let state = trogon_decider::Active::try_new(state).map_err(|_| ConnectionGrantWriteError::CommandIdConflict)?;
    match C::decide(state, command) {
        Ok(Decision::Events(events)) if events.len() == 1 => Ok(events
            .into_iter()
            .next()
            .unwrap_or_else(|| unreachable!("one event was present"))),
        Ok(_) => Err(ConnectionGrantWriteError::CommandIdConflict),
        Err(_) => Err(ConnectionGrantWriteError::CommandIdConflict),
    }
}

fn derive_scoped_id(command_id: CommandId, tenant: &[u8], project: &[u8], grant_id: &[u8]) -> CommandId {
    let mut key = Vec::with_capacity(24 + tenant.len() + project.len() + grant_id.len());
    for part in [tenant, project, grant_id] {
        key.extend_from_slice(&(part.len() as u64).to_be_bytes());
        key.extend_from_slice(part);
    }
    CommandId::derive(&command_id.as_uuid(), &key)
}

fn scope_project_id(scope: &ConnectionGrantScope) -> &str {
    scope
        .resource_parent
        .project_id
        .as_option()
        .map(|id| id.value.as_str())
        .unwrap_or_default()
}

fn unchanged(stream_revision: u64) -> ConnectionGrantWrite {
    ConnectionGrantWrite {
        stream_revision,
        event_id: None,
        outcome: ConnectionGrantWriteOutcome::Unchanged,
    }
}

fn grant_expiry(grant: &state_v1::ConnectionGrant) -> Result<&Timestamp, ConnectionGrantWriteError> {
    grant
        .terms
        .as_option()
        .and_then(|terms| terms.expires_at.as_option())
        .ok_or(ConnectionGrantWriteError::StreamIdentityMismatch)
}

fn valid_scope_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.contains(['.', '*', '>', '\t', '\n', '\r', ' '])
}

fn require_digest(digest: &types::Digest, field: &'static str) -> Result<(), ConnectionGrantAuthorityDataError> {
    if digest.algorithm != "sha256" || digest.value.len() != 32 {
        return Err(ConnectionGrantAuthorityDataError::Invalid(field));
    }
    Ok(())
}

fn require_timestamp(timestamp: &Timestamp, field: &'static str) -> Result<(), ConnectionGrantAuthorityDataError> {
    if timestamp.seconds <= 0 || !(0..1_000_000_000).contains(&timestamp.nanos) {
        return Err(ConnectionGrantAuthorityDataError::Invalid(field));
    }
    Ok(())
}

fn timestamp_gt(left: &Timestamp, right: &Timestamp) -> bool {
    (left.seconds, left.nanos) > (right.seconds, right.nanos)
}

fn timestamp_le(left: &Timestamp, right: &Timestamp) -> bool {
    (left.seconds, left.nanos) <= (right.seconds, right.nanos)
}

fn add_seconds(timestamp: &Timestamp, seconds: i64) -> Option<Timestamp> {
    Some(Timestamp {
        seconds: timestamp.seconds.checked_add(seconds)?,
        nanos: timestamp.nanos,
        ..Default::default()
    })
}

fn orphan_timeout_elapsed(genesis: (i64, u32), timeout: Duration, now: &Timestamp) -> bool {
    let timeout_seconds = i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX);
    let mut deadline_seconds = genesis.0.saturating_add(timeout_seconds);
    let mut deadline_nanos = genesis.1.saturating_add(timeout.subsec_nanos());
    if deadline_nanos >= 1_000_000_000 {
        deadline_seconds = deadline_seconds.saturating_add(1);
        deadline_nanos -= 1_000_000_000;
    }
    (now.seconds, now.nanos) >= (deadline_seconds, deadline_nanos as i32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttemptGrantClosureReason {
    AttemptEnded,
    ActivationFailed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttemptGrantClosure {
    pub grant_id: String,
    pub expected_revision: u64,
}

struct ConnectionGrantHistory {
    state: ConnectionGrantState,
    stream_revision: u64,
    genesis_recorded_at: Option<(i64, u32)>,
    events: Vec<StreamEvent>,
}
