//! Production-facing [`BrokerAdmission`] for native Connector acquisition.
//!
//! The adapter derives every authority from typed observations: the protected
//! invocation's acknowledged acceptance, the authenticated executor's current
//! registration, the ConnectionGrant, the live connection permit, the
//! effective Session egress rule, and the joined owner/app/release/connection
//! standing. Request fields only select those facts; they never override
//! them. A missing authority fails closed through
//! [`UnavailableFacts`](missing::UnavailableFacts).
//!
//! The existing Connector control JetStream readers are composed by
//! `ConnectorRuntimeHistory` when the `connector-authority` feature is on.
//! The ProviderAccountClaim history is composed by
//! `ProviderAccountClaimHistory` under the same feature.
//!
//! The remaining authorities have typed adapter seams but no production
//! source in this repository. Each adapter validates the exact scope and
//! treats a missing, cleared or terminal state as withdrawal:
//!
//! - `ConnectionAuditEvidence` reads an accepted `ConnectionAuditFact` plus
//!   its durable acknowledgement;
//! - `ConnectionGrantHistory` reads one ConnectionGrant stream's state;
//! - `ConnectionPermissionHistory` reads one ConnectionPermission history;
//! - `ScopedEgressPolicy` reads the effective Session egress evaluation;
//! - `ExecutorRegistry` still needs the executor/workload registration that
//!   binds reply xkey, revision, recovery fence, project scope and lease;
//! - `AccountBoundStanding` still needs `ProjectStandingSource` for project
//!   activity and owner access, and an `AccountClaimSource` for the claim.
//!
//! `UnavailableFacts` implements every port fail-closed, so an unwired
//! authority denies rather than inventing one.
//!
//! Admission returns a lease holding the exact observed facts. `reauthorize`
//! reloads them after asynchronous work and refuses any change.

use std::time::Duration;
#[cfg(feature = "connector-authority")]
mod account;
mod audit_history;
mod connector;
#[cfg(feature = "connector-authority")]
mod connector_runtime;
mod egress;
mod facts;
mod grant;
mod invocation;
mod lease;
mod missing;
mod owner;
mod permit;
mod ports;
mod workload;
pub(super) use workload::accepted_grant;

#[cfg(test)]
mod adapter_tests;
#[cfg(test)]
pub(super) mod tests;

#[cfg(feature = "connector-authority")]
pub use account::ProviderAccountClaimHistory;
pub use audit_history::{
    CallerSuppliedCorrelation, CallerSuppliedIdentityProbeCorrelation, ConnectionAuditHistory,
    ConnectionCorrelationEvidence, CorrelationProof, IdentityProbeAuditEvidence, IdentityProbeAuditHistory,
    IdentityProbeAuditQuery, IdentityProbeCorrelationProof, ProtectedAuditReader, RelayCorrelationOpenError,
    RelayJournalCorrelation,
};
pub use connector::ConnectorStanding;
#[cfg(feature = "connector-authority")]
pub use connector_runtime::ConnectorRuntimeHistory;
pub use egress::ScopedEgressPolicy;
#[cfg(feature = "connector-authority")]
pub use egress::{
    ProtectedSessionEgress, ReadySessionEgressContext, SessionEgressContext, SessionEgressContextSource,
    SessionEgressQuery,
};
pub use facts::{
    AccountClaimObservation, AccountClaimQuery, AdmissionError, AppObservation, AuditedInvocation,
    ConnectionGrantRecord, ConnectionObservation, ConnectionPermissionRecord, ConnectionStanding, EgressHolder,
    EgressObservation, EgressPolicyRecord, EgressScope, ExecutorRegistration, GrantObservation,
    InvocationAcknowledgement, InvocationEvidence, InvocationFactKind, InvocationUse, LinkedGrantStanding,
    OwnerStanding, PermitObservation, ProjectStanding, ReleaseObservation,
};
pub use grant::ConnectionGrantHistory;
pub use invocation::ConnectionAuditEvidence;
pub use lease::AdmissionLeaseState;
pub use missing::UnavailableFacts;
pub use owner::{AccountBoundOwner, AccountBoundStanding};
pub use permit::ConnectionPermissionHistory;
pub use ports::{
    AccountClaimSource, ConnectionGrantStateSource, ConnectionHistory, ConnectionPermissionStateSource,
    ConnectionStandingSource, EgressPolicyRecordSource, EgressPolicySource, EgressQuery, ExecutorRegistry,
    GrantHistory, InvocationAuditSource, InvocationEvidenceSource, InvocationQuery, OwnerQuery, OwnerStandingSource,
    PermitHistory, ProjectStandingSource,
};

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantRef, ConnectionUseMode, CredentialBinding, CredentialRoleName,
    HttpTransportProfile, InvocationId, McpExecutorProfile, ProxyBinding, ProxyBindingId,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{EgressHost, egress_destination};
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorReleaseStanding, CredentialRoleKind, user_exchange_profile,
};
use trogonai_connections_proto::connections::v1alpha1::{ConnectionLifecycle, authentication, user_exchange_grant};
use trogonai_connections_proto::grants::v1alpha1::{
    ConnectionGrantAudience, ConnectionGrantLifecycle, connection_grant_terms,
};
use trogonai_connections_proto::provider_apps::v1alpha1::ProviderAppLifecycle;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquisitionEvidence, AcquisitionMethod, AcquisitionRecipient, AppInstallationAcquisition,
    ClientCredentialsAcquisition, LinkedSubjectGrant, StaticCredentialAcquisition, StaticCredentialKind,
    StoredOAuthGrant, UserExchangeProtocol, UserTokenExchange, acquisition_method, acquisition_purpose,
    user_token_exchange,
};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleKind, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1::{ConnectionCeiling, ConnectionPermit, connection_target};

use super::ports::{AdmissionContext, AdmissionLease, AdmittedAcquisition, BrokerAdmission};
use facts::{DerivedUse, ObservedFacts};

/// Composes the authoritative sources into one [`BrokerAdmission`].
pub struct NativeAdmission<I, R, G, P, E, C, Cl = SystemClock> {
    invocations: I,
    executors: R,
    grants: G,
    permits: P,
    egress: E,
    standing: C,
    clock: Cl,
    invocation_window: Duration,
}

impl<I, R, G, P, E, C> NativeAdmission<I, R, G, P, E, C, SystemClock> {
    /// Wires the admission adapter to its authority ports.
    pub fn new(invocations: I, executors: R, grants: G, permits: P, egress: E, standing: C) -> Self {
        Self {
            invocations,
            executors,
            grants,
            permits,
            egress,
            standing,
            clock: SystemClock,
            invocation_window: DEFAULT_INVOCATION_WINDOW,
        }
    }
}

impl<I, R, G, P, E, C, Cl> NativeAdmission<I, R, G, P, E, C, Cl> {
    /// Uses a caller-supplied wall clock.
    pub fn with_clock(mut self, clock: Cl) -> Self {
        self.clock = clock;
        self
    }

    /// Bounds the admitted invocation window. The grant expiry and the
    /// acceptance time are the other bounds.
    pub fn with_invocation_window(mut self, window: Duration) -> Self {
        self.invocation_window = window;
        self
    }
}

impl<I, R, G, P, E, C, Cl> BrokerAdmission for NativeAdmission<I, R, G, P, E, C, Cl>
where
    I: InvocationEvidenceSource,
    R: ExecutorRegistry,
    G: GrantHistory,
    P: PermitHistory,
    E: EgressPolicySource,
    C: ConnectionStandingSource,
    Cl: EpochClock,
{
    type Error = AdmissionError;
    type Lease = AdmissionLeaseState;

    async fn admit(
        &self,
        context: &AdmissionContext,
        request: &AcquireCredentialRequest,
    ) -> Result<AdmittedAcquisition<Self::Lease>, Self::Error> {
        let (acceptance, lease) = self.observe(context, request).await?;
        Ok(AdmittedAcquisition { acceptance, lease })
    }

    async fn authorize_status(&self, context: &AdmissionContext) -> Result<(), Self::Error> {
        if context.request_digest().is_some() {
            return Err(AdmissionError::Denied("status context"));
        }
        let registration = self.executors.registration(context.caller()).await?;
        validate_registration(&registration, context, self.clock.system_time())?;
        let acquisition_ref = context.acquisition_ref();
        let tenant_id = acquisition_ref
            .tenant_id
            .as_option()
            .ok_or(AdmissionError::Denied("status tenant"))?;
        if &registration.tenant_id != tenant_id {
            return Err(AdmissionError::Denied("status tenant"));
        }
        if acquisition_ref
            .acquisition_id
            .as_option()
            .is_none_or(|id| id.sha256.len() != 32)
        {
            return Err(AdmissionError::Denied("status reference"));
        }
        if !registration.project_scope.is_empty() {
            let project = acquisition_ref
                .resource_parent
                .as_option()
                .and_then(|parent| parent.project_id.as_option())
                .ok_or(AdmissionError::Denied("status project"))?;
            if !registration
                .project_scope
                .iter()
                .any(|allowed| allowed == &project.value)
            {
                return Err(AdmissionError::Denied("status scope"));
            }
        }
        Ok(())
    }

    async fn reauthorize(
        &self,
        context: &AdmissionContext,
        lease: &Self::Lease,
        acceptance: &AcquisitionEvidence,
    ) -> Result<(), Self::Error> {
        lease.require_live()?;
        if !context.can_call(acceptance) || !context.verify_recipient(acceptance.recipient.as_option()) {
            return Err(AdmissionError::Denied("acceptance scope"));
        }
        let request = request_from_acceptance(acceptance)?;
        let (fresh, fresh_lease) = self.observe(context, &request).await?;
        if &fresh != acceptance || fresh_lease.facts() != lease.facts() {
            return Err(AdmissionError::Stale);
        }
        lease.require_live()
    }
}

impl<I, R, G, P, E, C, Cl> NativeAdmission<I, R, G, P, E, C, Cl>
where
    I: InvocationEvidenceSource,
    R: ExecutorRegistry,
    G: GrantHistory,
    P: PermitHistory,
    E: EgressPolicySource,
    C: ConnectionStandingSource,
    Cl: EpochClock,
{
    async fn observe(
        &self,
        context: &AdmissionContext,
        request: &AcquireCredentialRequest,
    ) -> Result<(AcquisitionEvidence, AdmissionLeaseState), AdmissionError> {
        let started = self.clock.system_time();
        let use_ref = request.r#use.as_option().ok_or(AdmissionError::Denied("use"))?;
        let invocation = request
            .invocation_id
            .as_option()
            .ok_or(AdmissionError::Denied("invocation"))?;
        let correlation = request
            .correlation_id
            .as_option()
            .ok_or(AdmissionError::Denied("correlation"))?;
        let purpose = request.purpose.as_option().ok_or(AdmissionError::Denied("purpose"))?;
        match purpose.purpose.as_ref() {
            Some(acquisition_purpose::Purpose::Initial(_)) => {}
            // Acceptance evidence proves only the new invocation. Replacement
            // also needs corroborated provider rejection of the prior generation.
            Some(acquisition_purpose::Purpose::Replacement(_)) => return Err(AdmissionError::Unavailable),
            None => return Err(AdmissionError::Denied("purpose")),
        }
        let request_digest = context
            .request_digest()
            .cloned()
            .ok_or(AdmissionError::Denied("request digest"))?;
        let (mode, grant_ref) = use_target(use_ref)?;
        let tenant_id = context
            .acquisition_ref()
            .tenant_id
            .as_option()
            .ok_or(AdmissionError::Denied("tenant"))?;
        if context.acquisition_ref().resource_parent.as_option() != grant_ref.resource_parent.as_option() {
            return Err(AdmissionError::Denied("grant parent"));
        }

        let invocation_evidence = self
            .invocations
            .acknowledgement(InvocationQuery {
                tenant_id: tenant_id.clone(),
                grant_ref: grant_ref.clone(),
                invocation_id: invocation.clone(),
                correlation_id: correlation.clone(),
            })
            .await?;
        validate_invocation(
            &invocation_evidence,
            tenant_id,
            grant_ref,
            invocation,
            correlation,
            mode,
            use_ref,
        )?;

        let executor = self.executors.registration(context.caller()).await?;
        validate_registration(&executor, context, started)?;
        if &executor.tenant_id != tenant_id {
            return Err(AdmissionError::Denied("executor tenant"));
        }
        if !executor.project_scope.is_empty() {
            let project = grant_ref
                .resource_parent
                .as_option()
                .and_then(|parent| parent.project_id.as_option())
                .ok_or(AdmissionError::Denied("executor project"))?;
            if !executor.project_scope.iter().any(|allowed| allowed == &project.value) {
                return Err(AdmissionError::Denied("executor scope"));
            }
        }

        let grant = self.grants.grant(grant_ref).await?;
        validate_grant(&grant, grant_ref, mode, &invocation_evidence, started)?;

        let connection_ref = grant
            .terms
            .connection_ref
            .as_option()
            .ok_or(AdmissionError::Denied("grant connection"))?;
        let standing = self.standing.standing(tenant_id, connection_ref).await?;
        validate_standing(&standing, &grant)?;

        let derived = derive_use(mode, use_ref, &grant, &standing)?;
        let permit = self
            .permits
            .permit(
                grant
                    .terms
                    .admitting_permit_ref
                    .as_option()
                    .ok_or(AdmissionError::Denied("admitting permit"))?,
            )
            .await?;
        validate_permit(
            &permit,
            &grant,
            &standing,
            &invocation_evidence,
            mode,
            &derived.destination,
        )?;

        let egress_query = EgressQuery {
            tenant_id: tenant_id.clone(),
            grant: grant.terms.clone(),
            connection_ref: connection_ref.clone(),
            destination: derived.destination.clone(),
        };
        let egress = self.egress.effective_egress(egress_query.clone()).await?;
        validate_egress(&egress, &egress_query)?;

        let now = self.clock.system_time();
        let deadline_at = bounded_deadline(&grant, &invocation_evidence, &executor, now, self.invocation_window)?;
        let deadline = timestamp(deadline_at)?;
        let acceptance = AcquisitionEvidence {
            r#use: request.r#use.clone(),
            granted_use: match &invocation_evidence.authorized_use {
                InvocationUse::Session(session) => MessageField::some(session.clone()),
                InvocationUse::Workload(_) => MessageField::none(),
            },
            workload_use: match &invocation_evidence.authorized_use {
                InvocationUse::Session(_) => MessageField::none(),
                InvocationUse::Workload(workload) => MessageField::some(workload.clone()),
            },
            delegated_use: match invocation_evidence.delegation.as_ref() {
                Some(delegation) => MessageField::some(delegation.clone()),
                None => MessageField::none(),
            },
            connection_ref: MessageField::some(connection_ref.clone()),
            authorization_generation: grant.terms.authorization_generation,
            credential_role: MessageField::some(derived.role),
            destination: MessageField::some(derived.destination),
            method: MessageField::some(derived.method),
            recipient: MessageField::some(AcquisitionRecipient {
                principal_id: MessageField::some(executor.principal_id.clone()),
                registration_revision: executor.registration_revision,
                recovery_fence: executor.recovery_fence,
                reply_key_sha256: executor.reply_key_sha256.clone(),
            }),
            correlation_id: MessageField::some(correlation.clone()),
            invocation_id: MessageField::some(invocation.clone()),
            request_digest: MessageField::some(request_digest),
            deadline: MessageField::some(deadline),
            purpose: request.purpose.clone(),
            permit_ref: MessageField::some(permit.policy_ref.clone()),
            egress_policy_ref: MessageField::some(egress.policy_ref.clone()),
        };
        let facts = ObservedFacts {
            invocation: invocation_evidence,
            executor,
            grant,
            permit,
            egress,
            standing,
            deadline_at,
        };
        let lease = AdmissionLeaseState::new(facts, instant_deadline(deadline_at, now));
        Ok((acceptance, lease))
    }
}

pub(super) fn use_target(
    use_ref: &trogonai_credential_broker_proto::v1alpha1::ConnectorCredentialUse,
) -> Result<(ConnectionUseMode, &ConnectionGrantRef), AdmissionError> {
    match use_ref.binding.as_ref() {
        Some(trogonai_credential_broker_proto::v1alpha1::connector_credential_use::Binding::HttpProxy(binding)) => {
            Ok((
                ConnectionUseMode::HttpProxy,
                binding
                    .grant_ref
                    .as_option()
                    .ok_or(AdmissionError::Denied("grant reference"))?,
            ))
        }
        Some(trogonai_credential_broker_proto::v1alpha1::connector_credential_use::Binding::McpSession(grant)) => Ok((
            ConnectionUseMode::McpSession,
            grant
                .grant_ref
                .as_option()
                .ok_or(AdmissionError::Denied("grant reference"))?,
        )),
        None => Err(AdmissionError::Denied("use binding")),
    }
}

fn validate_invocation(
    evidence: &InvocationEvidence,
    tenant_id: &NodeId,
    grant_ref: &ConnectionGrantRef,
    invocation: &InvocationId,
    correlation: &AuditCorrelationId,
    mode: ConnectionUseMode,
    use_ref: &trogonai_credential_broker_proto::v1alpha1::ConnectorCredentialUse,
) -> Result<(), AdmissionError> {
    if evidence.kind != InvocationFactKind::Accepted {
        return Err(AdmissionError::Denied("invocation not accepted"));
    }
    if evidence.acknowledgement.event_id.is_empty()
        || evidence.acknowledgement.stream.is_empty()
        || evidence.acknowledgement.sequence == 0
        || &evidence.acknowledgement.invocation_id != invocation
        || &evidence.acknowledgement.correlation_id != correlation
    {
        return Err(AdmissionError::Denied("acknowledgement"));
    }
    if &evidence.tenant_id != tenant_id
        || &evidence.invocation_id != invocation
        || &evidence.correlation_id != correlation
        || evidence.authorized_use.grant_ref() != Some(grant_ref)
        || evidence.mode != mode
        || evidence.authorization_generation == 0
        || evidence.connection_ref.connection_id.as_option().is_none()
        || evidence.permit_ref.stream_revision == 0
    {
        return Err(AdmissionError::Denied("invocation scope"));
    }
    match mode {
        ConnectionUseMode::HttpProxy => {
            let requested = match use_ref.binding.as_ref() {
                Some(trogonai_credential_broker_proto::v1alpha1::connector_credential_use::Binding::HttpProxy(
                    binding,
                )) => binding.binding_id.as_option(),
                _ => None,
            };
            if evidence.proxy_binding_id.as_ref() != requested || evidence.mcp_binding_id.is_some() {
                return Err(AdmissionError::Denied("invocation binding"));
            }
        }
        ConnectionUseMode::McpSession => {
            let Some(trogonai_credential_broker_proto::v1alpha1::connector_credential_use::Binding::McpSession(mcp)) =
                use_ref.binding.as_ref()
            else {
                return Err(AdmissionError::Denied("invocation binding"));
            };
            let requested = mcp.binding_id.as_option().filter(|id| !id.value.is_empty());
            if requested.is_none()
                || evidence.mcp_binding_id.as_ref() != requested
                || evidence.proxy_binding_id.is_some()
            {
                return Err(AdmissionError::Denied("invocation binding"));
            }
        }
        _ => return Err(AdmissionError::Denied("invocation mode")),
    }
    Ok(())
}

fn validate_registration(
    registration: &ExecutorRegistration,
    context: &AdmissionContext,
    now: SystemTime,
) -> Result<(), AdmissionError> {
    if registration.principal_id.value != context.runtime_service().as_str()
        || registration.registration_revision == 0
        || registration.recovery_fence == 0
        || registration.reply_key_sha256.len() != 32
        || registration.expires_at.is_some_and(|expires_at| expires_at <= now)
    {
        return Err(AdmissionError::Denied("executor registration"));
    }
    Ok(())
}

fn validate_grant(
    grant: &GrantObservation,
    grant_ref: &ConnectionGrantRef,
    mode: ConnectionUseMode,
    evidence: &InvocationEvidence,
    now: SystemTime,
) -> Result<(), AdmissionError> {
    if &grant.grant_ref != grant_ref || grant.stream_revision == 0 {
        return Err(AdmissionError::Denied("grant identity"));
    }
    if grant.lifecycle != ConnectionGrantLifecycle::Activated {
        return Err(AdmissionError::Denied("grant lifecycle"));
    }
    let terms = &grant.terms;
    match (terms.holder.as_ref(), &evidence.authorized_use) {
        (Some(connection_grant_terms::Holder::SessionAttempt(holder)), InvocationUse::Session(session))
            if holder.session_id.as_option() == session.session_id.as_option()
                && holder.execution_attempt_id == session.execution_attempt_id
                && holder.plan_digest.as_option() == session.plan_digest.as_option() => {}
        (Some(connection_grant_terms::Holder::Workload(holder)), InvocationUse::Workload(usage))
            if mode == ConnectionUseMode::HttpProxy
                && terms.mcp_binding.is_unset()
                && terms.resource_parent.as_option() == evidence.connection_ref.resource_parent.as_option()
                && workload::audited_use(holder, grant_ref, &evidence.tenant_id)? == *usage => {}
        _ => return Err(AdmissionError::Denied("grant holder")),
    }
    if terms.resource_parent.as_option() != grant_ref.resource_parent.as_option()
        || terms.mode.as_known() != Some(mode)
        || terms.connection_ref.as_option() != Some(&evidence.connection_ref)
        || terms.authorization_generation != evidence.authorization_generation
        || terms.admitting_permit_ref.as_option() != Some(&evidence.permit_ref)
        || terms.confirmation_key_thumbprint.as_option().is_none()
        || terms.authority_ceiling.as_option().is_none()
    {
        return Err(AdmissionError::Denied("grant terms"));
    }
    let expected_audience = match mode {
        ConnectionUseMode::HttpProxy => ConnectionGrantAudience::HttpProxy,
        ConnectionUseMode::McpSession => ConnectionGrantAudience::McpExecutor,
        _ => return Err(AdmissionError::Denied("grant mode")),
    };
    if terms.audience.as_known() != Some(expected_audience) {
        return Err(AdmissionError::Denied("grant audience"));
    }
    let expires_at = terms
        .expires_at
        .as_option()
        .and_then(timestamp_to_system)
        .ok_or(AdmissionError::Denied("grant expiry"))?;
    if expires_at <= now {
        return Err(AdmissionError::Denied("grant expired"));
    }
    Ok(())
}

fn validate_standing(standing: &ConnectionStanding, grant: &GrantObservation) -> Result<(), AdmissionError> {
    let connection = &standing.connection;
    let expected_ref = grant
        .terms
        .connection_ref
        .as_option()
        .ok_or(AdmissionError::Denied("grant connection"))?;
    if &connection.connection_ref != expected_ref
        || connection.stream_revision == 0
        || connection.lifecycle != ConnectionLifecycle::Active
        || Some(&connection.configuration_digest) != expected_ref.configuration_digest.as_option()
        || connection.configuration.connector_release_ref.as_option() != expected_ref.connector_release_ref.as_option()
        || connection.authorization.authorization_generation != grant.terms.authorization_generation
        || connection.provider_app_ref != connection.configuration.provider_app_ref.as_option().cloned()
    {
        return Err(AdmissionError::Denied("connection standing"));
    }
    let release_ref = expected_ref
        .connector_release_ref
        .as_option()
        .ok_or(AdmissionError::Denied("connection release"))?;
    if &standing.release.release_ref != release_ref
        || standing.release.stream_revision == 0
        || !matches!(
            standing.release.standing,
            ConnectorReleaseStanding::Published | ConnectorReleaseStanding::Deprecated
        )
    {
        return Err(AdmissionError::Denied("release standing"));
    }
    match connection.provider_app_ref.as_ref() {
        Some(app_ref) => {
            let app = standing.app.as_ref().ok_or(AdmissionError::Denied("app standing"))?;
            if &app.app_ref != app_ref || app.stream_revision == 0 || app.lifecycle != ProviderAppLifecycle::Active {
                return Err(AdmissionError::Denied("app standing"));
            }
        }
        None => {
            if standing.app.is_some() {
                return Err(AdmissionError::Denied("unexpected app"));
            }
        }
    }
    if !standing.owner.project_active || !standing.owner.owner_access || !standing.owner.account_bound {
        return Err(AdmissionError::Denied("owner standing"));
    }
    let granted = connection
        .authorization
        .granted_authority
        .as_option()
        .ok_or(AdmissionError::Denied("granted authority"))?;
    let planned = grant
        .terms
        .authority_ceiling
        .as_option()
        .ok_or(AdmissionError::Denied("authority ceiling"))?;
    if !scope_subset(&granted.scopes, &planned.scopes) {
        return Err(AdmissionError::Denied("authority widened"));
    }
    Ok(())
}

fn derive_use(
    mode: ConnectionUseMode,
    use_ref: &trogonai_credential_broker_proto::v1alpha1::ConnectorCredentialUse,
    grant: &GrantObservation,
    standing: &ConnectionStanding,
) -> Result<DerivedUse, AdmissionError> {
    let connection = &standing.connection;
    let release = &standing.release;
    let authentication = connection
        .configuration
        .authentication
        .as_option()
        .and_then(|authentication| authentication.method.as_ref())
        .ok_or(AdmissionError::Denied("authentication method"))?;
    match mode {
        ConnectionUseMode::HttpProxy => {
            if matches!(authentication, authentication::Method::McpOauth(_)) {
                return Err(AdmissionError::Denied("http authentication"));
            }
            let use_binding = match use_ref.binding.as_ref() {
                Some(trogonai_credential_broker_proto::v1alpha1::connector_credential_use::Binding::HttpProxy(
                    binding,
                )) => binding,
                _ => return Err(AdmissionError::Denied("http binding")),
            };
            let binding = grant
                .terms
                .proxy_binding
                .as_option()
                .ok_or(AdmissionError::Denied("grant binding"))?;
            validate_proxy_binding(binding, use_binding.binding_id.as_option())?;
            let role = binding
                .credential_role
                .as_option()
                .cloned()
                .ok_or(AdmissionError::Denied("anonymous binding"))?;
            let destination = binding
                .upstream
                .as_option()
                .cloned()
                .ok_or(AdmissionError::Denied("binding destination"))?;
            let proxy = release
                .definition
                .proxy
                .as_option()
                .ok_or(AdmissionError::Denied("release proxy"))?;
            if (binding.transport_profile == HttpTransportProfile::ModelSseHttpsV1
                || proxy.transport_profile == HttpTransportProfile::ModelSseHttpsV1)
                && (proxy.transport_profile != binding.transport_profile
                    || !matches!(authentication, authentication::Method::OauthAuthorizationGrant(_)))
            {
                return Err(AdmissionError::Denied("model stream"));
            }
            let api = proxy
                .api_destinations
                .iter()
                .find(|candidate| candidate.id.as_option() == binding.api_destination_id.as_option())
                .ok_or(AdmissionError::Denied("api destination"))?;
            if api.upstream.as_option() != Some(&destination)
                || !matches!(
                    api.authentication.as_ref(),
                    Some(trogonai_connections_proto::catalog::v1alpha1::api_destination::Authentication::CredentialRole(candidate)) if candidate.as_ref() == &role
                )
                || !release.definition.egress_hosts.iter().any(|host| host == &destination)
            {
                return Err(AdmissionError::Denied("api destination"));
            }
            if matches!(grant.terms.holder, Some(connection_grant_terms::Holder::Workload(_))) {
                workload::validate_model(grant, standing, proxy, api, &role, &destination)?;
            }
            let method = derive_method(authentication, standing, &role)?;
            Ok(DerivedUse {
                role,
                destination,
                method,
            })
        }
        ConnectionUseMode::McpSession => {
            let mcp = match use_ref.binding.as_ref() {
                Some(trogonai_credential_broker_proto::v1alpha1::connector_credential_use::Binding::McpSession(
                    grant,
                )) => grant,
                _ => return Err(AdmissionError::Denied("mcp binding")),
            };
            let authentication::Method::McpOauth(mcp_oauth) = authentication else {
                return Err(AdmissionError::Denied("mcp authentication"));
            };
            let binding = grant
                .terms
                .mcp_binding
                .as_option()
                .ok_or(AdmissionError::Denied("mcp binding"))?;
            if binding.binding_id.as_option() != mcp.binding_id.as_option()
                || binding.resource.as_option().is_none()
                || binding.resource.as_option() != mcp_oauth.resource_uri.as_option()
            {
                return Err(AdmissionError::Denied("mcp binding"));
            }
            let role = binding
                .credential_role
                .as_option()
                .cloned()
                .ok_or(AdmissionError::Denied("mcp role"))?;
            if role.value.is_empty() || mcp.credential_role.as_option() != Some(&role) {
                return Err(AdmissionError::Denied("mcp role"));
            }
            let profile = binding
                .executor_profile
                .as_known()
                .filter(|profile| *profile != McpExecutorProfile::Unspecified)
                .ok_or(AdmissionError::Denied("mcp executor profile"))?;
            if !release
                .definition
                .mcp
                .as_option()
                .is_some_and(|metadata| metadata.executor_profiles.contains(&profile.into()))
            {
                return Err(AdmissionError::Denied("mcp executor profile"));
            }
            let destination = mcp_destination(mcp_oauth)?;
            if !connection.mcp_endpoint_origins.iter().any(|host| host == &destination)
                || !release
                    .definition
                    .egress_hosts
                    .iter()
                    .chain(connection.acknowledged_egress_hosts.iter())
                    .any(|host| host == &destination)
            {
                return Err(AdmissionError::Denied("mcp destination"));
            }
            let method = derive_method(authentication, standing, &role)?;
            Ok(DerivedUse {
                role,
                destination,
                method,
            })
        }
        _ => Err(AdmissionError::Denied("use mode")),
    }
}

fn validate_proxy_binding(binding: &ProxyBinding, requested: Option<&ProxyBindingId>) -> Result<(), AdmissionError> {
    if binding.binding_id.as_option() != requested
        || binding.relay_origin.is_empty()
        || binding.api_destination_id.as_option().is_none()
        || !matches!(
            binding.transport_profile.as_known(),
            Some(HttpTransportProfile::FiniteBufferedHttpsV1 | HttpTransportProfile::ModelSseHttpsV1)
        )
    {
        return Err(AdmissionError::Denied("proxy binding"));
    }
    Ok(())
}

fn derive_method(
    authentication: &authentication::Method,
    standing: &ConnectionStanding,
    role: &CredentialRoleName,
) -> Result<AcquisitionMethod, AdmissionError> {
    let connection = &standing.connection;
    let release = &standing.release;
    let role_definition = release
        .definition
        .credential_roles
        .iter()
        .find(|candidate| candidate.role.as_option() == Some(role))
        .ok_or(AdmissionError::Denied("credential role"))?;
    let binding = connection
        .authorization
        .bindings
        .iter()
        .find(|candidate| candidate.role.as_option() == Some(role))
        .ok_or(AdmissionError::Denied("credential binding"))?;
    if binding.binding_generation == 0 {
        return Err(AdmissionError::Denied("binding generation"));
    }
    if role_definition.authentication_method.as_known() != Some(authentication_method(authentication)) {
        return Err(AdmissionError::Denied("role method"));
    }
    let app_ref = || {
        connection
            .provider_app_ref
            .clone()
            .ok_or(AdmissionError::Denied("provider app"))
    };
    let method = match authentication {
        authentication::Method::OauthAuthorizationGrant(_) | authentication::Method::McpOauth(_) => {
            require_role_kind(role_definition, CredentialRoleKind::OauthTokenSet)?;
            acquisition_method::Method::StoredOauth(Box::new(StoredOAuthGrant {
                provider_app_ref: MessageField::some(app_ref()?),
            }))
        }
        authentication::Method::ClientCredentials(_) => {
            require_role_kind(role_definition, CredentialRoleKind::OauthTokenSet)?;
            if release.definition.client_credentials.as_option().is_none() {
                return Err(AdmissionError::Denied("client credentials profile"));
            }
            acquisition_method::Method::ClientCredentials(Box::new(ClientCredentialsAcquisition {
                provider_app_ref: MessageField::some(app_ref()?),
            }))
        }
        authentication::Method::AppInstallation(_) => {
            acquisition_method::Method::AppInstallation(Box::new(AppInstallationAcquisition {
                provider_app_ref: MessageField::some(app_ref()?),
            }))
        }
        authentication::Method::ApiCredential(_) => {
            require_role_kind(role_definition, CredentialRoleKind::ApiKey)?;
            acquisition_method::Method::StaticCredential(Box::new(StaticCredentialAcquisition {
                kind: StaticCredentialKind::ApiKey.into(),
                binding_generation: binding.binding_generation,
            }))
        }
        authentication::Method::Basic(_) => {
            require_role_kind(role_definition, CredentialRoleKind::BasicCredential)?;
            acquisition_method::Method::StaticCredential(Box::new(StaticCredentialAcquisition {
                kind: StaticCredentialKind::Basic.into(),
                binding_generation: binding.binding_generation,
            }))
        }
        authentication::Method::UserExchange(exchange) => {
            return derive_user_exchange(exchange, standing, role_definition, binding);
        }
        authentication::Method::ServiceAccountJwt(_) | authentication::Method::None(_) => {
            return Err(AdmissionError::Denied("unsupported authentication"));
        }
    };
    Ok(AcquisitionMethod { method: Some(method) })
}

fn derive_user_exchange(
    exchange: &trogonai_connections_proto::connections::v1alpha1::UserExchangeGrant,
    standing: &ConnectionStanding,
    role_definition: &trogonai_connections_proto::catalog::v1alpha1::CredentialRoleDefinition,
    binding: &CredentialBinding,
) -> Result<AcquisitionMethod, AdmissionError> {
    let connection = &standing.connection;
    let release = &standing.release;
    require_role_kind(role_definition, CredentialRoleKind::OauthTokenSet)?;
    let profile = release
        .definition
        .user_exchange
        .as_option()
        .ok_or(AdmissionError::Denied("user exchange profile"))?;
    let protocol = match profile.protocol.as_ref() {
        Some(user_exchange_profile::Protocol::TokenExchange(_)) => UserExchangeProtocol::TokenExchange,
        Some(user_exchange_profile::Protocol::JwtBearer(_)) => UserExchangeProtocol::JwtBearer,
        None => return Err(AdmissionError::Denied("exchange protocol")),
    };
    let subject_source = match exchange.subject_source.as_ref() {
        Some(user_exchange_grant::SubjectSource::FederatedUser(_)) => {
            if !matches!(
                profile.subject_source.as_ref(),
                Some(user_exchange_profile::SubjectSource::FederatedUser(_))
            ) {
                return Err(AdmissionError::Denied("federated source"));
            }
            user_token_exchange::SubjectSource::FederatedUser(Box::default())
        }
        Some(user_exchange_grant::SubjectSource::OwnGrant(_)) => {
            if !matches!(
                profile.subject_source.as_ref(),
                Some(user_exchange_profile::SubjectSource::OwnGrantRole(_))
            ) {
                return Err(AdmissionError::Denied("own grant source"));
            }
            user_token_exchange::SubjectSource::OwnGrant(Box::default())
        }
        Some(user_exchange_grant::SubjectSource::LinkedGrant(linked_ref)) => {
            let source = match profile.subject_source.as_ref() {
                Some(user_exchange_profile::SubjectSource::LinkedGrant(source)) => source,
                _ => return Err(AdmissionError::Denied("linked source profile")),
            };
            if source.release.as_option() != linked_ref.connector_release_ref.as_option() {
                return Err(AdmissionError::Denied("linked source role"));
            }
            let linked = standing
                .linked_grant
                .as_ref()
                .ok_or(AdmissionError::Denied("linked standing"))?;
            if &linked.connection_ref != linked_ref.as_ref()
                || linked.lifecycle != ConnectionLifecycle::Active
                || linked.release_standing == ConnectorReleaseStanding::Blocked
                || linked
                    .app_lifecycle
                    .is_some_and(|lifecycle| lifecycle != ProviderAppLifecycle::Active)
                || !linked.owner_standing.project_active
                || !linked.owner_standing.owner_access
                || !linked.owner_standing.account_bound
                || linked.owner != connection.owner
                || !linked
                    .bindings
                    .iter()
                    .any(|candidate| candidate.role.as_option() == source.role.as_option())
            {
                return Err(AdmissionError::Denied("linked standing"));
            }
            user_token_exchange::SubjectSource::LinkedGrant(Box::new(LinkedSubjectGrant {
                connection_ref: MessageField::some(linked_ref.as_ref().clone()),
                authorization_generation: linked.authorization_generation,
            }))
        }
        None => return Err(AdmissionError::Denied("exchange source")),
    };
    let requester_app_ref = if profile.allow_unregistered_requester == Some(true) {
        MessageField::none()
    } else {
        MessageField::some(
            connection
                .provider_app_ref
                .clone()
                .ok_or(AdmissionError::Denied("requester app"))?,
        )
    };
    let actor_app_ref = exchange.actor_app_ref.as_option().cloned();
    let actor_required = matches!(
        profile.protocol.as_ref(),
        Some(user_exchange_profile::Protocol::TokenExchange(grant)) if grant.actor.as_option().is_some()
    );
    if (actor_required && actor_app_ref.is_none())
        || (actor_app_ref.is_some() && protocol != UserExchangeProtocol::TokenExchange)
    {
        return Err(AdmissionError::Denied("actor app"));
    }
    let _ = binding;
    Ok(AcquisitionMethod {
        method: Some(acquisition_method::Method::UserExchange(Box::new(UserTokenExchange {
            protocol: protocol.into(),
            requester_app_ref,
            actor_app_ref: match actor_app_ref {
                Some(actor) => MessageField::some(actor),
                None => MessageField::none(),
            },
            subject_source: Some(subject_source),
        }))),
    })
}

fn validate_permit(
    observed: &PermitObservation,
    grant: &GrantObservation,
    standing: &ConnectionStanding,
    evidence: &InvocationEvidence,
    mode: ConnectionUseMode,
    destination: &EgressHost,
) -> Result<(), AdmissionError> {
    let admitted_ref = grant
        .terms
        .admitting_permit_ref
        .as_option()
        .ok_or(AdmissionError::Denied("admitting permit"))?;
    if admitted_ref.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission)
        || admitted_ref.stream_revision == 0
        || observed.policy_ref.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission)
        || observed.policy_ref.stream_revision == 0
        || observed.policy_ref.subject.as_option() != admitted_ref.subject.as_option()
        || observed.policy_ref.stream_revision < admitted_ref.stream_revision
    {
        return Err(AdmissionError::Denied("permit reference"));
    }
    let mut last = AdmissionError::Denied("permit cleared");
    for permit in &observed.policy.permitted {
        match permit_admits(permit, observed, grant, standing, evidence, mode, destination) {
            Ok(()) => return Ok(()),
            Err(error) => last = error,
        }
    }
    Err(last)
}

fn permit_admits(
    permit: &ConnectionPermit,
    observed: &PermitObservation,
    grant: &GrantObservation,
    standing: &ConnectionStanding,
    evidence: &InvocationEvidence,
    mode: ConnectionUseMode,
    destination: &EgressHost,
) -> Result<(), AdmissionError> {
    let admitted_ref = grant
        .terms
        .admitting_permit_ref
        .as_option()
        .ok_or(AdmissionError::Denied("admitting permit"))?;
    let target = permit
        .target
        .as_option()
        .and_then(|target| target.target.as_ref())
        .ok_or(AdmissionError::Denied("permit target"))?;
    let connection = &standing.connection;
    let target_matches = match target {
        connection_target::Target::ConnectionId(id) => {
            connection.connection_ref.connection_id.as_option() == Some(id.as_ref())
        }
        connection_target::Target::Under(under) => {
            under.project_id.as_option()
                == connection
                    .connection_ref
                    .resource_parent
                    .as_option()
                    .and_then(|parent| parent.project_id.as_option())
        }
    };
    if !target_matches {
        return Err(AdmissionError::Denied("permit target"));
    }
    let mode_matches = if permit.modes.is_empty() {
        mode == ConnectionUseMode::HttpProxy
    } else {
        permit.modes.iter().any(|candidate| candidate.as_known() == Some(mode))
    };
    if !mode_matches {
        return Err(AdmissionError::Denied("permit mode"));
    }
    if let Some(ceiling) = permit.ceiling.as_option() {
        validate_ceiling(ceiling, standing, mode, destination)?;
    }
    let is_workload = matches!(evidence.authorized_use, InvocationUse::Workload(_));
    if is_workload {
        workload::validate_permit(observed, grant, permit, destination)?;
    } else if !permit.workload_purposes.is_empty()
        || matches!(
            observed
                .policy_ref
                .subject
                .as_option()
                .and_then(|subject| subject.subject.as_ref()),
            Some(policy_subject::Subject::Workload(_))
        )
    {
        return Err(AdmissionError::Denied("session permit"));
    }
    if let Some(person) = connection.owner.owner.as_ref().and_then(|owner| match owner {
        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::connection_owner::Owner::Person(
            person,
        ) => Some(person),
        _ => None,
    }) {
        let delegation = evidence
            .delegation
            .as_ref()
            .ok_or(AdmissionError::Denied("delegation"))?;
        if !matches!(target, connection_target::Target::ConnectionId(_))
            || (!is_workload
                && !matches!(
                    observed
                        .policy_ref
                        .subject
                        .as_option()
                        .and_then(|subject| subject.subject.as_ref()),
                    Some(policy_subject::Subject::AgentId(_))
                ))
            || delegation.owner.as_option() != person.principal_id.as_option()
            || delegation.delegating_permit_ref.as_option() != Some(admitted_ref)
        {
            return Err(AdmissionError::Denied("delegation"));
        }
    } else if is_workload || evidence.delegation.is_some() {
        return Err(AdmissionError::Denied("unexpected delegation"));
    }
    Ok(())
}

fn validate_ceiling(
    ceiling: &ConnectionCeiling,
    standing: &ConnectionStanding,
    mode: ConnectionUseMode,
    destination: &EgressHost,
) -> Result<(), AdmissionError> {
    let connector_id = standing
        .release
        .release_ref
        .resource_parent
        .as_option()
        .and_then(|parent| parent.connector_id.as_option());
    if ceiling.connector_id.as_option() != connector_id {
        return Err(AdmissionError::Denied("ceiling connector"));
    }
    if !ceiling.scopes.is_empty() {
        let granted = standing
            .connection
            .authorization
            .granted_authority
            .as_option()
            .ok_or(AdmissionError::Denied("granted authority"))?;
        if !scope_subset(&granted.scopes, &ceiling.scopes) {
            return Err(AdmissionError::Denied("ceiling scopes"));
        }
    }
    match mode {
        ConnectionUseMode::HttpProxy => {
            if let Some(restrictions) = ceiling.http_requests.as_option() {
                if restrictions.rules.is_empty()
                    || !restrictions
                        .rules
                        .iter()
                        .all(|rule| rule.host.as_option() == Some(destination))
                {
                    return Err(AdmissionError::Denied("ceiling destination"));
                }
            } else if ceiling.scopes.is_empty() {
                return Err(AdmissionError::Denied("ceiling mode"));
            }
        }
        ConnectionUseMode::McpSession => {
            if ceiling.mcp_tools.is_empty() {
                return Err(AdmissionError::Denied("ceiling tools"));
            }
        }
        _ => return Err(AdmissionError::Denied("ceiling mode")),
    }
    Ok(())
}

fn validate_egress(observed: &EgressObservation, query: &EgressQuery) -> Result<(), AdmissionError> {
    let expected_scope = EgressScope::for_query(query)?;
    if observed.scope != expected_scope || !expected_scope.permits_subject(&observed.policy_ref) {
        return Err(AdmissionError::Denied("egress scope"));
    }
    if observed.policy_ref.kind.as_known() != Some(PolicyRuleKind::EgressPermission)
        || observed.policy_ref.stream_revision == 0
    {
        return Err(AdmissionError::Denied("egress reference"));
    }
    if observed.policy.permitted.is_empty() {
        return Err(AdmissionError::Denied("egress cleared"));
    }
    let permitted = observed.policy.permitted.iter().any(|candidate| {
        matches!(
            candidate.destination.as_ref(),
            Some(egress_destination::Destination::Host(host)) if host.as_ref() == &query.destination
        )
    });
    if !permitted {
        return Err(AdmissionError::Denied("egress destination"));
    }
    Ok(())
}

fn bounded_deadline(
    grant: &GrantObservation,
    evidence: &InvocationEvidence,
    executor: &ExecutorRegistration,
    now: SystemTime,
    window: Duration,
) -> Result<SystemTime, AdmissionError> {
    let grant_expiry = grant
        .terms
        .expires_at
        .as_option()
        .and_then(timestamp_to_system)
        .ok_or(AdmissionError::Denied("grant expiry"))?;
    if evidence.accepted_at > now + MAX_CLOCK_SKEW {
        return Err(AdmissionError::Denied("acceptance time"));
    }
    let window_end = evidence
        .accepted_at
        .checked_add(window)
        .ok_or(AdmissionError::Denied("deadline"))?;
    let mut deadline = grant_expiry.min(window_end);
    if let Some(expires_at) = executor.expires_at {
        deadline = deadline.min(expires_at);
    }
    if deadline <= now {
        return Err(AdmissionError::Denied("deadline expired"));
    }
    Ok(deadline)
}

pub(super) fn request_from_acceptance(
    acceptance: &AcquisitionEvidence,
) -> Result<AcquireCredentialRequest, AdmissionError> {
    if acceptance.r#use.as_option().is_none()
        || acceptance.invocation_id.as_option().is_none()
        || acceptance.correlation_id.as_option().is_none()
        || acceptance.purpose.as_option().is_none()
    {
        return Err(AdmissionError::Denied("acceptance request"));
    }
    Ok(AcquireCredentialRequest {
        r#use: acceptance.r#use.clone(),
        invocation_id: acceptance.invocation_id.clone(),
        correlation_id: acceptance.correlation_id.clone(),
        purpose: acceptance.purpose.clone(),
    })
}

fn require_role_kind(
    role: &trogonai_connections_proto::catalog::v1alpha1::CredentialRoleDefinition,
    expected: CredentialRoleKind,
) -> Result<(), AdmissionError> {
    if role.kind.as_known() != Some(expected) {
        return Err(AdmissionError::Denied("credential role kind"));
    }
    Ok(())
}

fn authentication_method(method: &authentication::Method) -> AuthenticationMethod {
    match method {
        authentication::Method::OauthAuthorizationGrant(_) => AuthenticationMethod::OauthAuthorizationCode,
        authentication::Method::ApiCredential(_) => AuthenticationMethod::ApiKey,
        authentication::Method::Basic(_) => AuthenticationMethod::Basic,
        authentication::Method::ClientCredentials(_) => AuthenticationMethod::ClientCredentials,
        authentication::Method::ServiceAccountJwt(_) => AuthenticationMethod::ServiceAccountJwt,
        authentication::Method::AppInstallation(_) => AuthenticationMethod::AppInstallation,
        authentication::Method::McpOauth(_) => AuthenticationMethod::McpOauth,
        authentication::Method::None(_) => AuthenticationMethod::None,
        authentication::Method::UserExchange(_) => AuthenticationMethod::UserExchange,
    }
}

fn mcp_destination(
    mcp: &trogonai_connections_proto::connections::v1alpha1::McpOAuthAuthorization,
) -> Result<EgressHost, AdmissionError> {
    let uri = mcp
        .resource_uri
        .as_option()
        .ok_or(AdmissionError::Denied("mcp resource"))?;
    let parsed = url::Url::parse(&uri.value).map_err(|_| AdmissionError::Denied("mcp resource"))?;
    if parsed.scheme() != "https"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(AdmissionError::Denied("mcp resource"));
    }
    let host = parsed.host_str().ok_or(AdmissionError::Denied("mcp resource"))?;
    let port = parsed.port().unwrap_or(443);
    if port == 0 {
        return Err(AdmissionError::Denied("mcp resource"));
    }
    Ok(EgressHost {
        host: host.to_owned(),
        port: u32::from(port),
    })
}

fn scope_subset(
    actual: &[trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderScope],
    allowed: &[trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderScope],
) -> bool {
    actual.iter().all(|scope| allowed.contains(scope))
}

fn instant_deadline(deadline: SystemTime, now: SystemTime) -> Instant {
    let remaining = deadline.duration_since(now).unwrap_or_default();
    Instant::now() + remaining
}

fn timestamp(time: SystemTime) -> Result<Timestamp, AdmissionError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AdmissionError::Denied("timestamp"))?;
    Ok(Timestamp {
        seconds: i64::try_from(duration.as_secs()).map_err(|_| AdmissionError::Denied("timestamp"))?,
        nanos: i32::try_from(duration.subsec_nanos()).map_err(|_| AdmissionError::Denied("timestamp"))?,
        ..Default::default()
    })
}

fn timestamp_to_system(timestamp: &Timestamp) -> Option<SystemTime> {
    if timestamp.seconds < 0 || !(0..1_000_000_000).contains(&timestamp.nanos) {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::new(
        u64::try_from(timestamp.seconds).ok()?,
        u32::try_from(timestamp.nanos).ok()?,
    ))
}

mod constants;
pub(super) use constants::DEFAULT_INVOCATION_WINDOW;
use constants::MAX_CLOCK_SKEW;
