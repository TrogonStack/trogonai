//! Typed authoritative observations used by broker admission.
//!
//! Each observation is a fact read from an owning authority, never a value
//! copied from the acquisition request. A source that cannot answer returns
//! [`AdmissionError::Unavailable`], which fails closed.

use std::time::SystemTime;

use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    ConnectionAuditFact, DelegatedUse, GrantedUse, ModelInferenceUse,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionId, ConnectionOwner, ConnectionRef, ConnectorReleaseRef, CredentialBinding, CredentialRoleName, Digest,
    ProjectResourceParent, ProviderAccount, ProviderAccountClaimId, ProviderAccountFingerprint, ProviderAppRef,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{
    EgressHost, EgressPermissionPolicy,
};
use trogonai_connections_proto::account_claims::v1alpha1::ProviderAccountClaimLifecycle;
use trogonai_connections_proto::catalog::v1alpha1::{ConnectorDefinition, ConnectorReleaseStanding};
use trogonai_connections_proto::connections::v1alpha1::{
    AuthorizationRecord, ConnectionConfiguration, ConnectionLifecycle,
};
use trogonai_connections_proto::grants::state::v1alpha1::ConnectionGrant;
use trogonai_connections_proto::grants::v1alpha1::{ConnectionGrantLifecycle, ConnectionGrantTerms};
use trogonai_connections_proto::provider_apps::v1alpha1::ProviderAppLifecycle;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadPrincipal;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef;
use trogonai_policy_proto::connection_permissions::state::v1alpha1::InitializedConnectionPermission;
use trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionPermissionPolicy;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

/// Why admission could not produce authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AdmissionError {
    /// An owning authority was unavailable or has no such fact.
    #[error("an authoritative admission source is unavailable")]
    Unavailable,
    /// The observed facts do not authorize this invocation.
    #[error("admission denied: {0}")]
    Denied(&'static str),
    /// A fact changed or expired between admission and reauthorization.
    #[error("admission facts changed or expired")]
    Stale,
}

/// The durable acknowledgement of one protected invocation acceptance.
#[derive(Clone, Debug, PartialEq)]
pub struct InvocationAcknowledgement {
    pub event_id: String,
    pub stream: String,
    pub sequence: u64,
    pub invocation_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::InvocationId,
    pub correlation_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuditCorrelationId,
}

/// Which audit fact was observed for the invocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvocationFactKind {
    /// The invocation was accepted and may request a credential.
    Accepted,
    /// The invocation already completed.
    Completed,
    /// The invocation was refused before acceptance.
    Denied,
}

/// Only grant-backed audit facts authorize a broker invocation.
#[derive(Clone, Debug, PartialEq)]
pub enum InvocationUse {
    Session(GrantedUse),
    Workload(ModelInferenceUse),
}

impl InvocationUse {
    pub(super) fn grant_ref(
        &self,
    ) -> Option<&trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef> {
        match self {
            Self::Session(session) => session.grant_ref.as_option(),
            Self::Workload(workload) => workload.grant_ref.as_option(),
        }
    }
}

/// The protected invocation's acknowledged acceptance fact.
#[derive(Clone, Debug, PartialEq)]
pub struct InvocationEvidence {
    pub kind: InvocationFactKind,
    pub acknowledgement: InvocationAcknowledgement,
    pub tenant_id: NodeId,
    pub invocation_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::InvocationId,
    pub correlation_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuditCorrelationId,
    pub accepted_at: SystemTime,
    pub authorized_use: InvocationUse,
    pub connection_ref: ConnectionRef,
    pub mode: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionUseMode,
    pub authorization_generation: u64,
    pub permit_ref: PolicyRuleRef,
    pub delegation: Option<DelegatedUse>,
    pub proxy_binding_id:
        Option<trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProxyBindingId>,
    pub mcp_binding_id: Option<trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::McpBindingId>,
}

/// The authenticated executor's current service registration.
#[derive(Clone, Debug, PartialEq)]
pub struct ExecutorRegistration {
    pub tenant_id: NodeId,
    pub principal_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::PrincipalId,
    pub registration_revision: u64,
    pub recovery_fence: u64,
    pub reply_key_sha256: Vec<u8>,
    /// Empty means every project in the tenant. Otherwise the acquisition's
    /// Session project must be named here.
    pub project_scope: Vec<String>,
    /// End of the registration's bounded lease. `None` is only for a source
    /// whose authority has no lease; a production registration should set it.
    pub expires_at: Option<SystemTime>,
}

/// One ConnectionGrant stream's current state.
#[derive(Clone, Debug, PartialEq)]
pub struct GrantObservation {
    pub grant_ref: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef,
    pub terms: ConnectionGrantTerms,
    pub lifecycle: ConnectionGrantLifecycle,
    pub stream_revision: u64,
}

/// The live connection-permission rule that admits the use.
#[derive(Clone, Debug, PartialEq)]
pub struct PermitObservation {
    pub policy_ref: PolicyRuleRef,
    pub policy: ConnectionPermissionPolicy,
}

/// The holder whose egress policy was evaluated.
#[derive(Clone, Debug, PartialEq)]
pub enum EgressHolder {
    Session(SessionId),
    Workload(WorkloadPrincipal),
}

/// The exact tenant, grant holder and Connection an effective egress policy was
/// evaluated for.
#[derive(Clone, Debug, PartialEq)]
pub struct EgressScope {
    pub tenant_id: NodeId,
    pub holder: EgressHolder,
    pub connection_ref: ConnectionRef,
}

/// The effective egress rule for the admitted destination.
#[derive(Clone, Debug, PartialEq)]
pub struct EgressObservation {
    pub policy_ref: PolicyRuleRef,
    pub policy: EgressPermissionPolicy,
    pub scope: EgressScope,
}

/// One accepted invocation fact plus the durable acknowledgement that stored
/// it. The audit fact supplies the accepted use; the acknowledgement supplies
/// the correlation id and stream position the fact itself does not carry.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditedInvocation {
    pub acknowledgement: InvocationAcknowledgement,
    pub fact: ConnectionAuditFact,
}

/// One ConnectionGrant stream's present state, read from its owner.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionGrantRecord {
    pub grant_ref: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef,
    pub grant: ConnectionGrant,
    pub stream_revision: u64,
}

/// One ConnectionPermission history's present state, read from its owner.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionPermissionRecord {
    pub policy_ref: PolicyRuleRef,
    pub permission: InitializedConnectionPermission,
    pub stream_revision: u64,
}

/// One effective egress evaluation, read from its owner.
#[derive(Clone, Debug, PartialEq)]
pub struct EgressPolicyRecord {
    pub scope: EgressScope,
    pub policy_ref: PolicyRuleRef,
    pub policy: EgressPermissionPolicy,
}

/// The exact provider-account claim to read.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountClaimQuery {
    pub tenant_id: NodeId,
    pub connection_ref: ConnectionRef,
    pub claim_id: ProviderAccountClaimId,
    pub provider_account: ProviderAccount,
}

/// One ProviderAccountClaim stream's present state.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountClaimObservation {
    pub claim_id: ProviderAccountClaimId,
    pub fingerprint: ProviderAccountFingerprint,
    pub lifecycle: ProviderAccountClaimLifecycle,
    pub holder: Option<ConnectionId>,
    pub resource_parent: ProjectResourceParent,
    pub stream_revision: u64,
}

/// Live project and owner-access facts. These come from the hierarchy and
/// project authorities, not from the Connection aggregate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProjectStanding {
    pub project_active: bool,
    pub owner_access: bool,
}

/// The current Connection aggregate facts needed for admission.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionObservation {
    pub connection_ref: ConnectionRef,
    pub configuration_digest: Digest,
    pub configuration: ConnectionConfiguration,
    pub authorization: AuthorizationRecord,
    pub owner: ConnectionOwner,
    pub provider_app_ref: Option<ProviderAppRef>,
    pub lifecycle: ConnectionLifecycle,
    pub mcp_endpoint_origins: Vec<EgressHost>,
    pub acknowledged_egress_hosts: Vec<EgressHost>,
    pub stream_revision: u64,
}

/// The pinned release and its live standing.
#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseObservation {
    pub release_ref: ConnectorReleaseRef,
    pub standing: ConnectorReleaseStanding,
    pub definition: ConnectorDefinition,
    pub stream_revision: u64,
}

/// The pinned ProviderApp and its live standing.
#[derive(Clone, Debug, PartialEq)]
pub struct AppObservation {
    pub app_ref: ProviderAppRef,
    pub lifecycle: ProviderAppLifecycle,
    pub stream_revision: u64,
}

/// Live owner, project and account-claim standing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnerStanding {
    pub project_active: bool,
    pub owner_access: bool,
    pub account_bound: bool,
}

/// A linked user-exchange source's current standing.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkedGrantStanding {
    pub connection_ref: ConnectionRef,
    pub authorization_generation: u64,
    pub lifecycle: ConnectionLifecycle,
    pub release_standing: ConnectorReleaseStanding,
    pub app_lifecycle: Option<ProviderAppLifecycle>,
    pub owner: ConnectionOwner,
    pub owner_standing: OwnerStanding,
    pub bindings: Vec<CredentialBinding>,
}

/// The joined live standing of one Connection.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionStanding {
    pub connection: ConnectionObservation,
    pub release: ReleaseObservation,
    pub app: Option<AppObservation>,
    pub owner: OwnerStanding,
    pub linked_grant: Option<LinkedGrantStanding>,
}

/// Every fact an admission lease must see unchanged before publication.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ObservedFacts {
    pub(crate) invocation: InvocationEvidence,
    pub(crate) executor: ExecutorRegistration,
    pub(crate) grant: GrantObservation,
    pub(crate) permit: PermitObservation,
    pub(crate) egress: EgressObservation,
    pub(crate) standing: ConnectionStanding,
    pub(crate) deadline_at: SystemTime,
}

/// The role and destination selected from trusted state.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DerivedUse {
    pub(crate) role: CredentialRoleName,
    pub(crate) destination: EgressHost,
    pub(crate) method: trogonai_credential_broker_proto::v1alpha1::AcquisitionMethod,
}
