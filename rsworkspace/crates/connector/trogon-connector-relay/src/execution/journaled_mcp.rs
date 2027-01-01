//! Journal-protected, transport-neutral composition for admitted MCP tool
//! calls.
//!
//! The executor is the only path from an admitted MCP invocation to the
//! provider effect. It claims the existing relay journal, requires durable
//! audit acceptance, acquires a credential through the broker-only port,
//! revalidates live authority, appends an acknowledged owner/restore-fenced
//! send intent, and only then invokes the typed single-effect port. A lost
//! send-intent acknowledgement never authorizes a send, and replay never
//! returns provider content.

use std::future::Future;

use trogon_aauth_verify::{SystemTimeSource, TimeSource as _};
use trogon_decider_runtime::StreamPosition;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, Digest, InvocationId, McpToolName,
};
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionPurpose, ConnectorCredentialUse, connector_credential_use,
};
use trogonai_secrets_exchange_proto::v1alpha1::McpGrantRef;

use super::mcp::MAX_ADMITTED_TOOLS;
use super::{
    AcceptanceAcknowledgement, AcquisitionPort, AdmissionError, AdmittedInvocation, AdmittedMcpGrant,
    BrokerOnlyAcquisition, BrokerOnlyAcquisitionError, McpEgressPort, McpEgressRequest, McpRequestError,
    McpToolRequest, McpToolResponse,
};
use crate::journal::{
    ClaimInvocation, RecordAcceptance, RecordSendIntent, RecordTerminal, RelayCompletionDetails, RelayInvocationKey,
    RelayInvocationKeyError, RelayInvocationState, RelayJournal, RelayPhase,
};

/// Opaque MCP binding identity fixed by trusted admission.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct McpEgressBindingId(String);

impl McpEgressBindingId {
    pub fn new(value: impl Into<String>) -> Result<Self, McpAuthorityError> {
        let value = value.into();
        if value.is_empty()
            || value.chars().count() > MAX_BINDING_ID_CHARS
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(McpAuthorityError::InvalidBindingId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for McpEgressBindingId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Identity of the exact signed MCP request admitted by trusted verification.
///
/// The content digest commits to the original signed bytes. It is never
/// recomputed from decoded JSON, which would permit a different request to
/// share one invocation.
#[derive(Clone, Debug, PartialEq)]
pub struct McpSignedRequestIdentity {
    key_id: String,
    invocation_id: InvocationId,
    binding_id: McpEgressBindingId,
    tool: McpToolName,
    content_digest: Digest,
    expires_at: i64,
}

impl McpSignedRequestIdentity {
    pub fn new(
        key_id: impl Into<String>,
        invocation_id: InvocationId,
        binding_id: McpEgressBindingId,
        tool: McpToolName,
        content_digest: Digest,
        expires_at: i64,
    ) -> Result<Self, McpAuthorityError> {
        let key_id = key_id.into();
        if key_id.is_empty() || key_id.chars().count() > MAX_SIGNING_KEY_ID_CHARS {
            return Err(McpAuthorityError::InvalidSigningKey);
        }
        if invocation_id.value.is_empty() {
            return Err(AdmissionError::MissingInvocation.into());
        }
        validate_tool_name(&tool)?;
        if content_digest.value.is_empty() {
            return Err(McpAuthorityError::MissingContentDigest);
        }
        if content_digest.algorithm != "sha256" || content_digest.value.len() != 32 {
            return Err(McpAuthorityError::InvalidContentDigest);
        }
        if expires_at <= 0 {
            return Err(McpAuthorityError::MissingExpiry);
        }
        Ok(Self {
            key_id,
            invocation_id,
            binding_id,
            tool,
            content_digest,
            expires_at,
        })
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn binding_id(&self) -> &McpEgressBindingId {
        &self.binding_id
    }

    pub const fn tool(&self) -> &McpToolName {
        &self.tool
    }

    pub const fn content_digest(&self) -> &Digest {
        &self.content_digest
    }

    pub const fn expires_at(&self) -> i64 {
        self.expires_at
    }
}

/// Trusted inputs for one admitted MCP invocation.
///
/// Construction is expected after exact-byte signature verification and
/// authoritative admission. The value carries no destination, profile, or
/// credential authority of its own.
#[derive(Clone, Debug)]
pub struct McpExecutionAuthorityParts {
    pub tenant: String,
    pub granted_use: GrantedUse,
    pub credential_use: ConnectorCredentialUse,
    pub correlation_id: AuditCorrelationId,
    pub purpose: AcquisitionPurpose,
    pub admitted_tools: Vec<McpToolName>,
    pub signed_request: McpSignedRequestIdentity,
    pub request: McpToolRequest,
    pub grant_expires_at: i64,
    pub owner_fence: u64,
    pub restore_epoch: u64,
}

/// Validated authority boundary for one MCP invocation.
#[derive(Clone, Debug)]
pub struct McpExecutionAuthority {
    tenant: String,
    granted_use: GrantedUse,
    credential_use: ConnectorCredentialUse,
    correlation_id: AuditCorrelationId,
    purpose: AcquisitionPurpose,
    grant: McpGrantRef,
    grant_id: String,
    grant_project: String,
    binding_id: McpEgressBindingId,
    invocation_id: InvocationId,
    admitted_tools: Vec<McpToolName>,
    signed_request: McpSignedRequestIdentity,
    request: McpToolRequest,
    grant_expires_at: i64,
    owner_fence: u64,
    restore_epoch: u64,
}

impl McpExecutionAuthority {
    pub fn new(parts: McpExecutionAuthorityParts) -> Result<Self, McpAuthorityError> {
        let McpExecutionAuthorityParts {
            tenant,
            granted_use,
            credential_use,
            correlation_id,
            purpose,
            admitted_tools,
            signed_request,
            request,
            grant_expires_at,
            owner_fence,
            restore_epoch,
        } = parts;

        if tenant.is_empty() {
            return Err(McpAuthorityError::MissingTenant);
        }
        if !granted_use.session_id.is_set() {
            return Err(AdmissionError::MissingSession.into());
        }
        if granted_use.execution_attempt_id.is_empty() {
            return Err(AdmissionError::MissingAttempt.into());
        }
        if !granted_use.plan_digest.is_set() {
            return Err(AdmissionError::MissingPlan.into());
        }
        if correlation_id.value.is_empty() {
            return Err(AdmissionError::MissingCorrelation.into());
        }

        let grant = match credential_use.binding.as_ref() {
            Some(connector_credential_use::Binding::McpSession(grant)) => grant.as_ref().clone(),
            _ => return Err(McpAuthorityError::WrongUseMode),
        };
        AdmittedMcpGrant::new(grant.clone())?;
        if grant.binding_id.as_option().map(|id| id.value.as_str()) != Some(signed_request.binding_id().as_str()) {
            return Err(AdmissionError::BindingMismatch.into());
        }
        if granted_use.grant_ref.as_option() != grant.grant_ref.as_option() {
            return Err(AdmissionError::GrantMismatch.into());
        }
        let grant_ref = grant.grant_ref.as_option().ok_or(AdmissionError::MissingGrant)?;
        let grant_id = grant_ref
            .grant_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .map(|id| id.value.clone())
            .ok_or(AdmissionError::MissingGrant)?;
        let grant_project = grant_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .filter(|project| !project.value.is_empty())
            .map(|project| project.value.clone())
            .ok_or(AdmissionError::MissingGrant)?;

        if admitted_tools.is_empty() {
            return Err(McpAuthorityError::NoAdmittedTools);
        }
        if admitted_tools.len() > MAX_ADMITTED_TOOLS {
            return Err(McpAuthorityError::TooManyTools);
        }
        for (index, tool) in admitted_tools.iter().enumerate() {
            validate_tool_name(tool)?;
            if admitted_tools[..index].contains(tool) {
                return Err(McpAuthorityError::DuplicateTool);
            }
        }
        if !admitted_tools.contains(signed_request.tool()) {
            return Err(McpAuthorityError::ToolNotAdmitted);
        }
        if request.tool() != signed_request.tool() {
            return Err(McpAuthorityError::RequestMismatch);
        }
        if grant_expires_at <= 0 {
            return Err(McpAuthorityError::MissingGrantExpiry);
        }
        if signed_request.expires_at() > grant_expires_at {
            return Err(McpAuthorityError::ProofOutlivesGrant);
        }
        if owner_fence == 0 {
            return Err(McpAuthorityError::MissingOwnerFence);
        }

        Ok(Self {
            tenant,
            granted_use,
            credential_use,
            correlation_id,
            purpose,
            grant,
            grant_id,
            grant_project,
            binding_id: signed_request.binding_id().clone(),
            invocation_id: signed_request.invocation_id().clone(),
            admitted_tools,
            signed_request,
            request,
            grant_expires_at,
            owner_fence,
            restore_epoch,
        })
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub const fn granted_use(&self) -> &GrantedUse {
        &self.granted_use
    }

    pub const fn credential_use(&self) -> &ConnectorCredentialUse {
        &self.credential_use
    }

    pub const fn correlation_id(&self) -> &AuditCorrelationId {
        &self.correlation_id
    }

    pub const fn purpose(&self) -> &AcquisitionPurpose {
        &self.purpose
    }

    pub const fn grant(&self) -> &McpGrantRef {
        &self.grant
    }

    pub fn grant_id(&self) -> &str {
        &self.grant_id
    }

    pub fn grant_project(&self) -> &str {
        &self.grant_project
    }

    pub const fn binding_id(&self) -> &McpEgressBindingId {
        &self.binding_id
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub fn admitted_tools(&self) -> &[McpToolName] {
        &self.admitted_tools
    }

    pub const fn signed_request(&self) -> &McpSignedRequestIdentity {
        &self.signed_request
    }

    pub const fn request(&self) -> &McpToolRequest {
        &self.request
    }

    pub const fn grant_expires_at(&self) -> i64 {
        self.grant_expires_at
    }

    pub const fn owner_fence(&self) -> u64 {
        self.owner_fence
    }

    pub const fn restore_epoch(&self) -> u64 {
        self.restore_epoch
    }

    pub fn journal_key(&self) -> Result<RelayInvocationKey, RelayInvocationKeyError> {
        RelayInvocationKey::new(
            self.tenant.clone(),
            self.grant_project.clone(),
            self.grant_id.clone(),
            self.invocation_id.value.clone(),
        )
    }

    fn admitted_invocation(
        &self,
        acknowledgement: AcceptanceAcknowledgement,
    ) -> Result<AdmittedInvocation, AdmissionError> {
        let invocation = AdmittedInvocation::from_acknowledged(
            self.granted_use.clone(),
            self.credential_use.clone(),
            self.invocation_id.clone(),
            self.correlation_id.clone(),
            self.purpose.clone(),
            acknowledgement,
        )?;
        AdmittedMcpGrant::new(self.grant.clone())?.authorize(&invocation)?;
        Ok(invocation)
    }
}

/// Live authority evidence for an already admitted MCP invocation.
#[derive(Clone, Debug, PartialEq)]
pub struct McpRevalidatedAuthority {
    grant: McpGrantRef,
    binding_id: McpEgressBindingId,
    invocation_id: InvocationId,
    grant_expires_at: i64,
}

impl McpRevalidatedAuthority {
    pub fn new(
        grant: McpGrantRef,
        binding_id: McpEgressBindingId,
        invocation_id: InvocationId,
        grant_expires_at: i64,
    ) -> Result<Self, McpAuthorityError> {
        if grant_expires_at <= 0 {
            return Err(McpAuthorityError::MissingGrantExpiry);
        }
        Ok(Self {
            grant,
            binding_id,
            invocation_id,
            grant_expires_at,
        })
    }

    pub const fn grant(&self) -> &McpGrantRef {
        &self.grant
    }

    pub const fn binding_id(&self) -> &McpEgressBindingId {
        &self.binding_id
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn grant_expires_at(&self) -> i64 {
        self.grant_expires_at
    }
}

/// Durable audit acceptance port. Implementations must publish the acceptance
/// fact and return only after the audit stream acknowledges it.
pub trait McpAuditAcceptancePort: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn record_acceptance(
        &self,
        authority: &McpExecutionAuthority,
    ) -> impl Future<Output = Result<AcceptanceAcknowledgement, Self::Error>> + Send;
}

/// Live authority check performed immediately before the send intent.
pub trait McpInvocationRevalidator: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn revalidate(
        &self,
        authority: &McpExecutionAuthority,
    ) -> impl Future<Output = Result<McpRevalidatedAuthority, Self::Error>> + Send;
}

/// Proof that this caller's owned send-intent append was acknowledged.
///
/// The constructor is private to this module. A recovery worker that only
/// observes `SEND_INTENT` cannot obtain one, so it cannot send.
#[derive(Debug)]
pub struct McpSendAuthorization {
    invocation_id: InvocationId,
    binding_id: McpEgressBindingId,
    owner_fence: u64,
    stream_position: StreamPosition,
    restore_epoch: u64,
}

impl McpSendAuthorization {
    const fn new(
        invocation_id: InvocationId,
        binding_id: McpEgressBindingId,
        owner_fence: u64,
        stream_position: StreamPosition,
        restore_epoch: u64,
    ) -> Self {
        Self {
            invocation_id,
            binding_id,
            owner_fence,
            stream_position,
            restore_epoch,
        }
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn binding_id(&self) -> &McpEgressBindingId {
        &self.binding_id
    }

    pub const fn owner_fence(&self) -> u64 {
        self.owner_fence
    }

    pub const fn stream_position(&self) -> StreamPosition {
        self.stream_position
    }

    pub const fn restore_epoch(&self) -> u64 {
        self.restore_epoch
    }
}

/// The single provider effect available to this composition.
///
/// Implementations must not retry, follow redirects, or otherwise repeat the
/// effect. `McpSendAuthorization` is consumed so only the caller whose
/// send-intent append was acknowledged can invoke it.
pub trait McpEffectPort: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn send(
        &self,
        request: McpEgressRequest,
        authorization: McpSendAuthorization,
    ) -> impl Future<Output = Result<McpToolResponse, Self::Error>> + Send;
}

/// Adapts the existing typed MCP egress port to the authorized single-effect
/// boundary without changing the provider transport contract.
pub struct McpEgressEffect<E> {
    inner: E,
}

impl<E> McpEgressEffect<E> {
    pub const fn new(inner: E) -> Self {
        Self { inner }
    }

    pub const fn inner(&self) -> &E {
        &self.inner
    }
}

impl<E> McpEffectPort for McpEgressEffect<E>
where
    E: McpEgressPort,
{
    type Error = E::Error;

    async fn send(
        &self,
        request: McpEgressRequest,
        _authorization: McpSendAuthorization,
    ) -> Result<McpToolResponse, Self::Error> {
        self.inner.send(request).await
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpReplayStatus {
    Claimed,
    Audited,
    SendIntent,
    Completed,
    NotSent,
    OutcomeUnknown,
}

impl McpReplayStatus {
    const fn from_phase(phase: RelayPhase) -> Option<Self> {
        match phase {
            RelayPhase::Missing => None,
            RelayPhase::Claimed => Some(Self::Claimed),
            RelayPhase::Audited => Some(Self::Audited),
            RelayPhase::SendIntent => Some(Self::SendIntent),
            RelayPhase::Completed => Some(Self::Completed),
            RelayPhase::NotSent => Some(Self::NotSent),
            RelayPhase::OutcomeUnknown => Some(Self::OutcomeUnknown),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum McpInvocationDenialError {
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("signed request or grant has expired")]
    Expired,
    #[error("live authority is unavailable")]
    AuthorityUnavailable,
    #[error("live authority does not match the admitted invocation")]
    AuthorityMismatch,
    #[error("durable audit acknowledgement does not match the invocation")]
    AuditAcceptanceMismatch,
    #[error("restore epoch does not match the admitted invocation")]
    RestoreEpochMismatch,
    #[error("relay journal state does not match the admitted invocation")]
    JournalStateMismatch,
}

pub use McpInvocationDenialError as McpInvocationDenial;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpJournalNotSentReason {
    AuditNotAcknowledged,
    AcceptanceNotAcknowledged,
    CredentialUnavailable,
    SendIntentNotAcknowledged,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpUnknownOutcomeReason {
    SendIntentAcknowledgementLost,
    ProviderEffectUncertain,
    TerminalNotAcknowledged,
    OwnerReplaced,
    RestoreFenceMismatch,
    JournalStateMismatch,
}

/// Safe result of one journaled MCP invocation.
///
/// Only `Completed` carries provider content, and only after durable terminal
/// acceptance. Replay and lost-acknowledgement outcomes never carry a body.
#[derive(Clone, Debug, PartialEq)]
pub enum JournaledMcpOutcome {
    Completed(McpToolResponse),
    Denied(McpInvocationDenial),
    NotSent(McpJournalNotSentReason),
    Replay(McpReplayStatus),
    OutcomeUnknown(McpUnknownOutcomeReason),
}

#[derive(Debug, thiserror::Error)]
pub enum JournaledMcpError {
    #[error("relay journal is unavailable")]
    Journal(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("relay invocation key is invalid")]
    Key(#[from] RelayInvocationKeyError),
    #[error("invalid relay journal command: {0}")]
    Command(#[from] crate::RelayCommandError),
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum McpAuthorityError {
    #[error("tenant is required")]
    MissingTenant,
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("MCP binding id is invalid")]
    InvalidBindingId,
    #[error("signed request key id is invalid")]
    InvalidSigningKey,
    #[error("signed request content digest is missing")]
    MissingContentDigest,
    #[error("signed request content digest must be a sha256 digest")]
    InvalidContentDigest,
    #[error("signed request expiry is required")]
    MissingExpiry,
    #[error("grant expiry is required")]
    MissingGrantExpiry,
    #[error("signed request outlives its grant")]
    ProofOutlivesGrant,
    #[error("owner fence is required")]
    MissingOwnerFence,
    #[error("credential use is not an MCP session")]
    WrongUseMode,
    #[error("MCP execution requires at least one admitted tool")]
    NoAdmittedTools,
    #[error("MCP tool allowlist exceeds the bounded profile")]
    TooManyTools,
    #[error("MCP tool allowlist contains a duplicate tool")]
    DuplicateTool,
    #[error("MCP tool name is invalid")]
    InvalidTool(#[from] McpRequestError),
    #[error("signed tool is not in the admitted MCP allowlist")]
    ToolNotAdmitted,
    #[error("tool request does not match the signed request")]
    RequestMismatch,
}

/// Transport-neutral production composition for one admitted MCP invocation.
pub struct JournaledMcpExecutor<J, P, A, R, E> {
    journal: J,
    acquisition: BrokerOnlyAcquisition<P>,
    audit: A,
    revalidator: R,
    effect: E,
}

impl<J, P, A, R, E> JournaledMcpExecutor<J, P, A, R, E> {
    pub fn new(journal: J, acquisition: BrokerOnlyAcquisition<P>, audit: A, revalidator: R, effect: E) -> Self {
        Self {
            journal,
            acquisition,
            audit,
            revalidator,
            effect,
        }
    }

    pub const fn journal(&self) -> &J {
        &self.journal
    }

    pub const fn acquisition(&self) -> &BrokerOnlyAcquisition<P> {
        &self.acquisition
    }

    pub const fn audit(&self) -> &A {
        &self.audit
    }

    pub const fn revalidator(&self) -> &R {
        &self.revalidator
    }

    pub const fn effect(&self) -> &E {
        &self.effect
    }
}

impl<J, P, A, R, E> JournaledMcpExecutor<J, P, A, R, E>
where
    J: RelayJournal,
    P: AcquisitionPort,
    A: McpAuditAcceptancePort,
    R: McpInvocationRevalidator,
    E: McpEffectPort,
{
    /// Runs one admitted invocation. A second call with the same invocation
    /// identity is a replay and never reaches audit, acquisition, or effect.
    pub async fn execute(&self, authority: &McpExecutionAuthority) -> Result<JournaledMcpOutcome, JournaledMcpError> {
        let now = SystemTimeSource.now();
        if authority.signed_request().expires_at() <= now || authority.grant_expires_at() <= now {
            return Ok(JournaledMcpOutcome::Denied(McpInvocationDenial::Expired));
        }

        let key = authority.journal_key()?;
        let claim = ClaimInvocation::new(key.clone(), authority.binding_id().as_str(), authority.owner_fence())?
            .with_restore_epoch(authority.restore_epoch())
            .with_max_acknowledged_expiry(authority.grant_expires_at());
        if let Err(error) = self.journal.claim(claim).await {
            return self.claim_failed(authority, error).await;
        }

        let state = self.load(&key).await?;
        if state.phase() != RelayPhase::Claimed {
            return Ok(
                Self::replay_outcome(state.phase()).unwrap_or(JournaledMcpOutcome::OutcomeUnknown(
                    McpUnknownOutcomeReason::JournalStateMismatch,
                )),
            );
        }
        if state.owner_fence() != authority.owner_fence() {
            return Ok(
                Self::replay_outcome(state.phase()).unwrap_or(JournaledMcpOutcome::OutcomeUnknown(
                    McpUnknownOutcomeReason::OwnerReplaced,
                )),
            );
        }
        if state.restore_epoch() != authority.restore_epoch() {
            self.record_terminal_with_restore(
                authority,
                state.restore_epoch(),
                RelayCompletionDetails::NotSent {
                    reason: "restore epoch did not match the admitted invocation".to_owned(),
                },
            )
            .await?;
            return Ok(JournaledMcpOutcome::Denied(McpInvocationDenial::RestoreEpochMismatch));
        }
        if state.binding_id() != Some(authority.binding_id().as_str())
            || state.max_acknowledged_expiry() != Some(authority.grant_expires_at())
        {
            self.record_not_sent(authority, "journal claim did not retain the admitted binding")
                .await?;
            return Ok(JournaledMcpOutcome::Denied(McpInvocationDenial::JournalStateMismatch));
        }

        let acknowledgement = match self.audit.record_acceptance(authority).await {
            Ok(acknowledgement) => acknowledgement,
            Err(_) => {
                self.record_not_sent(authority, "durable audit acceptance failed")
                    .await?;
                return Ok(JournaledMcpOutcome::NotSent(
                    McpJournalNotSentReason::AuditNotAcknowledged,
                ));
            }
        };
        if acknowledgement.invocation_id() != authority.invocation_id()
            || acknowledgement.correlation_id() != authority.correlation_id()
        {
            self.record_not_sent(authority, "durable audit acknowledgement did not match")
                .await?;
            return Ok(JournaledMcpOutcome::Denied(
                McpInvocationDenial::AuditAcceptanceMismatch,
            ));
        }
        let acceptance = acknowledgement.clone();
        if let Err(error) = self
            .journal
            .record_acceptance(
                RecordAcceptance::new(key.clone(), authority.owner_fence(), acknowledgement)?
                    .with_restore_epoch(authority.restore_epoch()),
            )
            .await
        {
            return self.acceptance_not_acknowledged(authority, error).await;
        }

        let invocation = match authority.admitted_invocation(acceptance.clone()) {
            Ok(invocation) => invocation,
            Err(error) => {
                self.record_not_sent(authority, "admitted invocation did not match its authority")
                    .await?;
                return Ok(JournaledMcpOutcome::Denied(McpInvocationDenial::Admission(error)));
            }
        };
        let credential = match self.acquisition.acquire(&invocation).await {
            Ok(credential) => credential,
            Err(BrokerOnlyAcquisitionError::Admission(error)) => {
                self.record_not_sent(authority, "broker-only acquisition was refused")
                    .await?;
                return Ok(JournaledMcpOutcome::Denied(McpInvocationDenial::Admission(error)));
            }
            Err(_) => {
                self.record_not_sent(authority, "credential acquisition did not complete")
                    .await?;
                return Ok(JournaledMcpOutcome::NotSent(
                    McpJournalNotSentReason::CredentialUnavailable,
                ));
            }
        };

        let revalidated = match self.revalidator.revalidate(authority).await {
            Ok(revalidated) => revalidated,
            Err(_) => {
                self.record_not_sent(authority, "live authority revalidation failed")
                    .await?;
                return Ok(JournaledMcpOutcome::Denied(McpInvocationDenial::AuthorityUnavailable));
            }
        };
        if revalidated.grant() != authority.grant()
            || revalidated.binding_id() != authority.binding_id()
            || revalidated.invocation_id() != authority.invocation_id()
        {
            self.record_not_sent(authority, "live authority did not match the admitted invocation")
                .await?;
            return Ok(JournaledMcpOutcome::Denied(McpInvocationDenial::AuthorityMismatch));
        }
        let effective_expiry = authority
            .grant_expires_at()
            .min(revalidated.grant_expires_at())
            .min(authority.signed_request().expires_at());
        if effective_expiry <= SystemTimeSource.now() {
            self.record_not_sent(authority, "signed request or grant expired before send")
                .await?;
            return Ok(JournaledMcpOutcome::Denied(McpInvocationDenial::Expired));
        }

        let send_intent_position = match self
            .journal
            .record_send_intent(
                RecordSendIntent::new(key.clone(), authority.owner_fence())?
                    .with_restore_epoch(authority.restore_epoch()),
            )
            .await
        {
            Ok(position) => position,
            Err(error) => return self.send_intent_not_acknowledged(authority, error).await,
        };

        // The owner may have been replaced after the intent committed. Only
        // the current owner may turn that intent into a provider effect.
        let state = self.load(&key).await?;
        if state.phase() != RelayPhase::SendIntent {
            return Ok(
                Self::replay_outcome(state.phase()).unwrap_or(JournaledMcpOutcome::OutcomeUnknown(
                    McpUnknownOutcomeReason::JournalStateMismatch,
                )),
            );
        }
        if state.owner_fence() != authority.owner_fence() {
            return Ok(
                Self::replay_outcome(state.phase()).unwrap_or(JournaledMcpOutcome::OutcomeUnknown(
                    McpUnknownOutcomeReason::OwnerReplaced,
                )),
            );
        }
        if state.restore_epoch() != authority.restore_epoch() {
            let _ = self
                .record_outcome_unknown_with_restore(
                    authority,
                    state.restore_epoch(),
                    "restore epoch changed after send intent",
                )
                .await;
            return Ok(JournaledMcpOutcome::OutcomeUnknown(
                McpUnknownOutcomeReason::RestoreFenceMismatch,
            ));
        }
        if state.binding_id() != Some(authority.binding_id().as_str()) {
            let _ = self
                .record_outcome_unknown(authority, "journal binding changed after send intent")
                .await;
            return Ok(JournaledMcpOutcome::OutcomeUnknown(
                McpUnknownOutcomeReason::JournalStateMismatch,
            ));
        }

        let authorization = McpSendAuthorization::new(
            authority.invocation_id().clone(),
            authority.binding_id().clone(),
            authority.owner_fence(),
            send_intent_position,
            authority.restore_epoch(),
        );
        let request = McpEgressRequest::from_send_intent(
            &authorization,
            acceptance,
            authority.grant().clone(),
            authority.request().clone(),
            credential,
        );
        match self.effect.send(request, authorization).await {
            Ok(response) => Ok(self.finish_response(authority, response).await),
            Err(_) => {
                let _ = self
                    .record_outcome_unknown(authority, "provider effect is uncertain")
                    .await;
                Ok(JournaledMcpOutcome::OutcomeUnknown(
                    McpUnknownOutcomeReason::ProviderEffectUncertain,
                ))
            }
        }
    }

    async fn claim_failed(
        &self,
        authority: &McpExecutionAuthority,
        error: J::Error,
    ) -> Result<JournaledMcpOutcome, JournaledMcpError> {
        let error = JournaledMcpError::Journal(Box::new(error));
        let key = authority.journal_key()?;
        match self.load(&key).await {
            Ok(state) => match Self::replay_outcome(state.phase()) {
                Some(outcome) => Ok(outcome),
                None => Err(error),
            },
            Err(_) => Err(error),
        }
    }

    async fn acceptance_not_acknowledged(
        &self,
        authority: &McpExecutionAuthority,
        error: J::Error,
    ) -> Result<JournaledMcpOutcome, JournaledMcpError> {
        let error = JournaledMcpError::Journal(Box::new(error));
        let key = authority.journal_key()?;
        let state = match self.load(&key).await {
            Ok(state) => state,
            Err(_) => return Err(error),
        };
        if state.owner_fence() != authority.owner_fence() {
            return Ok(
                Self::replay_outcome(state.phase()).unwrap_or(JournaledMcpOutcome::OutcomeUnknown(
                    McpUnknownOutcomeReason::OwnerReplaced,
                )),
            );
        }
        match state.phase() {
            RelayPhase::Claimed | RelayPhase::Audited => {
                self.journal
                    .record_terminal(
                        RecordTerminal::new(
                            key,
                            authority.owner_fence(),
                            RelayCompletionDetails::NotSent {
                                reason: "durable acceptance was not acknowledged".to_owned(),
                            },
                        )?
                        .with_restore_epoch(state.restore_epoch()),
                    )
                    .await
                    .map_err(|error| JournaledMcpError::Journal(Box::new(error)))?;
                Ok(JournaledMcpOutcome::NotSent(
                    McpJournalNotSentReason::AcceptanceNotAcknowledged,
                ))
            }
            phase => match Self::replay_outcome(phase) {
                Some(outcome) => Ok(outcome),
                None => Err(error),
            },
        }
    }

    async fn send_intent_not_acknowledged(
        &self,
        authority: &McpExecutionAuthority,
        error: J::Error,
    ) -> Result<JournaledMcpOutcome, JournaledMcpError> {
        let error = JournaledMcpError::Journal(Box::new(error));
        let key = authority.journal_key()?;
        let state = match self.load(&key).await {
            Ok(state) => state,
            Err(_) => return Err(error),
        };
        if state.owner_fence() != authority.owner_fence() {
            return Ok(
                Self::replay_outcome(state.phase()).unwrap_or(JournaledMcpOutcome::OutcomeUnknown(
                    McpUnknownOutcomeReason::OwnerReplaced,
                )),
            );
        }
        match state.phase() {
            RelayPhase::Claimed | RelayPhase::Audited => {
                self.journal
                    .record_terminal(
                        RecordTerminal::new(
                            key,
                            authority.owner_fence(),
                            RelayCompletionDetails::NotSent {
                                reason: "send intent was not acknowledged".to_owned(),
                            },
                        )?
                        .with_restore_epoch(state.restore_epoch()),
                    )
                    .await
                    .map_err(|error| JournaledMcpError::Journal(Box::new(error)))?;
                Ok(JournaledMcpOutcome::NotSent(
                    McpJournalNotSentReason::SendIntentNotAcknowledged,
                ))
            }
            RelayPhase::SendIntent => {
                self.journal
                    .record_terminal(
                        RecordTerminal::new(
                            key,
                            authority.owner_fence(),
                            RelayCompletionDetails::OutcomeUnknown {
                                reason: "send intent acknowledgement was lost; no provider request was sent".to_owned(),
                            },
                        )?
                        .with_restore_epoch(state.restore_epoch()),
                    )
                    .await
                    .map_err(|error| JournaledMcpError::Journal(Box::new(error)))?;
                Ok(JournaledMcpOutcome::OutcomeUnknown(
                    McpUnknownOutcomeReason::SendIntentAcknowledgementLost,
                ))
            }
            phase => match Self::replay_outcome(phase) {
                Some(outcome) => Ok(outcome),
                None => Err(error),
            },
        }
    }

    async fn record_not_sent(&self, authority: &McpExecutionAuthority, reason: &str) -> Result<(), JournaledMcpError> {
        let key = authority.journal_key()?;
        let state = self.load(&key).await?;
        if state.owner_fence() != authority.owner_fence() {
            return Ok(());
        }
        if matches!(state.phase(), RelayPhase::Claimed | RelayPhase::Audited) {
            self.journal
                .record_terminal(
                    RecordTerminal::new(
                        key,
                        authority.owner_fence(),
                        RelayCompletionDetails::NotSent {
                            reason: reason.to_owned(),
                        },
                    )?
                    .with_restore_epoch(state.restore_epoch()),
                )
                .await
                .map_err(|error| JournaledMcpError::Journal(Box::new(error)))?;
        }
        Ok(())
    }

    async fn record_terminal_with_restore(
        &self,
        authority: &McpExecutionAuthority,
        restore_epoch: u64,
        outcome: RelayCompletionDetails,
    ) -> Result<(), JournaledMcpError> {
        let key = authority.journal_key()?;
        self.journal
            .record_terminal(
                RecordTerminal::new(key, authority.owner_fence(), outcome)?.with_restore_epoch(restore_epoch),
            )
            .await
            .map_err(|error| JournaledMcpError::Journal(Box::new(error)))
    }

    async fn record_outcome_unknown(
        &self,
        authority: &McpExecutionAuthority,
        reason: &str,
    ) -> Result<(), JournaledMcpError> {
        self.record_outcome_unknown_with_restore(authority, authority.restore_epoch(), reason)
            .await
    }

    async fn record_outcome_unknown_with_restore(
        &self,
        authority: &McpExecutionAuthority,
        restore_epoch: u64,
        reason: &str,
    ) -> Result<(), JournaledMcpError> {
        let key = authority.journal_key()?;
        let state = self.load(&key).await?;
        if state.owner_fence() != authority.owner_fence() || state.phase() != RelayPhase::SendIntent {
            return Ok(());
        }
        self.journal
            .record_terminal(
                RecordTerminal::new(
                    key,
                    authority.owner_fence(),
                    RelayCompletionDetails::OutcomeUnknown {
                        reason: reason.to_owned(),
                    },
                )?
                .with_restore_epoch(restore_epoch),
            )
            .await
            .map_err(|error| JournaledMcpError::Journal(Box::new(error)))
    }

    async fn finish_response(
        &self,
        authority: &McpExecutionAuthority,
        response: McpToolResponse,
    ) -> JournaledMcpOutcome {
        let terminal = RelayCompletionDetails::Completed {
            result: MCP_TOOL_RESULT.to_owned(),
            response_bytes: 0,
        };
        let key = match authority.journal_key() {
            Ok(key) => key,
            Err(_) => {
                return JournaledMcpOutcome::OutcomeUnknown(McpUnknownOutcomeReason::TerminalNotAcknowledged);
            }
        };
        let Ok(command) = RecordTerminal::new(key.clone(), authority.owner_fence(), terminal) else {
            return JournaledMcpOutcome::OutcomeUnknown(McpUnknownOutcomeReason::TerminalNotAcknowledged);
        };
        if self
            .journal
            .record_terminal(command.with_restore_epoch(authority.restore_epoch()))
            .await
            .is_ok()
        {
            return JournaledMcpOutcome::Completed(response);
        }
        match self.load(&key).await {
            Ok(state)
                if state.phase() == RelayPhase::Completed
                    && state.owner_fence() == authority.owner_fence()
                    && state.completion().is_some_and(|completion| {
                        matches!(&completion.details,
                            RelayCompletionDetails::Completed { result, response_bytes: 0 }
                                if result == MCP_TOOL_RESULT
                        )
                    }) =>
            {
                JournaledMcpOutcome::Completed(response)
            }
            _ => JournaledMcpOutcome::OutcomeUnknown(McpUnknownOutcomeReason::TerminalNotAcknowledged),
        }
    }

    async fn load(&self, key: &RelayInvocationKey) -> Result<RelayInvocationState, JournaledMcpError> {
        self.journal
            .load(key)
            .await
            .map_err(|error| JournaledMcpError::Journal(Box::new(error)))
    }

    fn replay_outcome(phase: RelayPhase) -> Option<JournaledMcpOutcome> {
        McpReplayStatus::from_phase(phase).map(JournaledMcpOutcome::Replay)
    }
}

fn validate_tool_name(tool: &McpToolName) -> Result<(), McpRequestError> {
    if tool.value.is_empty() {
        return Err(McpRequestError::EmptyToolName);
    }
    if tool.value.chars().count() > MAX_TOOL_NAME_CHARS {
        return Err(McpRequestError::ToolNameTooLong);
    }
    if tool.value.chars().any(char::is_control) {
        return Err(McpRequestError::ToolNameControlCharacter);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

mod constants;
use constants::MAX_BINDING_ID_CHARS;
use constants::MAX_SIGNING_KEY_ID_CHARS;
use constants::MAX_TOOL_NAME_CHARS;
pub(super) use constants::MCP_TOOL_RESULT;
