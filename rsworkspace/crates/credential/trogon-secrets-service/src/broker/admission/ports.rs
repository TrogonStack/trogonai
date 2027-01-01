//! Narrow authority ports composed by the broker admission adapter.
//!
//! The adapter never reads request-selected authority. Each port answers one
//! typed question from its owning history or registry. Implementations must
//! fail closed: an unavailable, stale or unknown fact is an error, never an
//! implicit allow.

use std::future::Future;

use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantRef, ConnectionOwner, ConnectionRef, ConnectorReleaseRef, InvocationId,
    ProviderAccount, ProviderAccountClaimId, ProviderAppRef,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::grants::v1alpha1::ConnectionGrantTerms;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef;

use super::facts::{
    AccountClaimObservation, AccountClaimQuery, AdmissionError, AppObservation, AuditedInvocation,
    ConnectionGrantRecord, ConnectionObservation, ConnectionPermissionRecord, ConnectionStanding, EgressObservation,
    EgressPolicyRecord, ExecutorRegistration, GrantObservation, InvocationEvidence, OwnerStanding, PermitObservation,
    ProjectStanding, ReleaseObservation,
};

/// The exact protected invocation to look up.
#[derive(Clone, Debug, PartialEq)]
pub struct InvocationQuery {
    pub tenant_id: NodeId,
    pub grant_ref: ConnectionGrantRef,
    pub invocation_id: InvocationId,
    pub correlation_id: AuditCorrelationId,
}

/// The effective egress question for one admitted use.
#[derive(Clone, Debug, PartialEq)]
pub struct EgressQuery {
    pub tenant_id: NodeId,
    pub grant: ConnectionGrantTerms,
    pub connection_ref: ConnectionRef,
    pub destination: EgressHost,
}

/// The owner/project/account question for one Connection.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnerQuery {
    pub tenant_id: NodeId,
    pub connection_ref: ConnectionRef,
    pub owner: ConnectionOwner,
    pub provider_account: Option<ProviderAccount>,
    pub account_claim_id: Option<ProviderAccountClaimId>,
}

/// Reads the acknowledged acceptance fact for one protected invocation.
pub trait InvocationEvidenceSource: Send + Sync {
    fn acknowledgement(
        &self,
        query: InvocationQuery,
    ) -> impl Future<Output = Result<InvocationEvidence, AdmissionError>> + Send;
}

/// Reads the accepted ConnectionAuditFact and its durable acknowledgement for
/// one protected invocation.
///
/// The production owner is the connection audit history. The relay journal
/// alone is insufficient: it records the claim and acknowledgement, not the
/// accepted fact.
pub trait InvocationAuditSource: Send + Sync {
    fn accepted(
        &self,
        query: InvocationQuery,
    ) -> impl Future<Output = Result<AuditedInvocation, AdmissionError>> + Send;
}

/// Resolves the authenticated runtime service's current registration.
pub trait ExecutorRegistry: Send + Sync {
    fn registration(
        &self,
        caller: &crate::ReleaseCaller,
    ) -> impl Future<Output = Result<ExecutorRegistration, AdmissionError>> + Send;
}

/// Reads one ConnectionGrant stream.
pub trait GrantHistory: Send + Sync {
    fn grant(
        &self,
        reference: &ConnectionGrantRef,
    ) -> impl Future<Output = Result<GrantObservation, AdmissionError>> + Send;
}

/// Reads one ConnectionGrant stream's present state.
pub trait ConnectionGrantStateSource: Send + Sync {
    fn grant_state(
        &self,
        reference: &ConnectionGrantRef,
    ) -> impl Future<Output = Result<ConnectionGrantRecord, AdmissionError>> + Send;
}

/// Reads the live connection-permission rule named by a grant.
pub trait PermitHistory: Send + Sync {
    fn permit(
        &self,
        reference: &trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef,
    ) -> impl Future<Output = Result<PermitObservation, AdmissionError>> + Send;
}

/// Reads one ConnectionPermission history's present state.
pub trait ConnectionPermissionStateSource: Send + Sync {
    fn permission(
        &self,
        reference: &PolicyRuleRef,
    ) -> impl Future<Output = Result<ConnectionPermissionRecord, AdmissionError>> + Send;
}

/// Resolves the effective Session egress rule for one destination.
pub trait EgressPolicySource: Send + Sync {
    fn effective_egress(
        &self,
        query: EgressQuery,
    ) -> impl Future<Output = Result<EgressObservation, AdmissionError>> + Send;
}

/// Reads the effective Session egress evaluation for one destination.
pub trait EgressPolicyRecordSource: Send + Sync {
    fn effective(&self, query: EgressQuery) -> impl Future<Output = Result<EgressPolicyRecord, AdmissionError>> + Send;
}

/// Reads the Connection, release and ProviderApp histories.
///
/// This is the narrow shape the existing Connector control JetStream readers
/// already provide.
pub trait ConnectionHistory: Send + Sync {
    fn connection(
        &self,
        reference: &ConnectionRef,
    ) -> impl Future<Output = Result<ConnectionObservation, AdmissionError>> + Send;

    fn release(
        &self,
        reference: &ConnectorReleaseRef,
    ) -> impl Future<Output = Result<ReleaseObservation, AdmissionError>> + Send;

    fn app(&self, reference: &ProviderAppRef) -> impl Future<Output = Result<AppObservation, AdmissionError>> + Send;
}

/// Reads owner, project and account-claim standing.
pub trait OwnerStandingSource: Send + Sync {
    fn owner(&self, query: OwnerQuery) -> impl Future<Output = Result<OwnerStanding, AdmissionError>> + Send;
}

/// Reads live project and owner-access standing from the hierarchy and
/// project authorities.
pub trait ProjectStandingSource: Send + Sync {
    fn project_standing(
        &self,
        query: &OwnerQuery,
    ) -> impl Future<Output = Result<ProjectStanding, AdmissionError>> + Send;
}

/// Reads one ProviderAccountClaim stream.
pub trait AccountClaimSource: Send + Sync {
    fn claim(
        &self,
        query: AccountClaimQuery,
    ) -> impl Future<Output = Result<AccountClaimObservation, AdmissionError>> + Send;
}

/// Reads the joined live standing of one Connection.
pub trait ConnectionStandingSource: Send + Sync {
    fn standing(
        &self,
        tenant_id: &NodeId,
        reference: &ConnectionRef,
    ) -> impl Future<Output = Result<ConnectionStanding, AdmissionError>> + Send;
}
