//! Fail-closed stand-ins for authorities the repository does not own yet.
//!
//! Wiring one of these is explicit: the corresponding acquisition path stays
//! unavailable until a real source is supplied. There is no permissive
//! default.

use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantRef, ConnectionRef, ConnectorReleaseRef, ProviderAppRef,
};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef;

use super::facts::{
    AccountClaimObservation, AccountClaimQuery, AdmissionError, AppObservation, AuditedInvocation,
    ConnectionGrantRecord, ConnectionObservation, ConnectionPermissionRecord, ConnectionStanding, EgressObservation,
    EgressPolicyRecord, ExecutorRegistration, GrantObservation, InvocationEvidence, OwnerStanding, PermitObservation,
    ProjectStanding, ReleaseObservation,
};
use super::ports::{
    AccountClaimSource, ConnectionGrantStateSource, ConnectionHistory, ConnectionPermissionStateSource,
    ConnectionStandingSource, EgressPolicyRecordSource, EgressPolicySource, EgressQuery, ExecutorRegistry,
    GrantHistory, InvocationAuditSource, InvocationEvidenceSource, InvocationQuery, OwnerQuery, OwnerStandingSource,
    PermitHistory, ProjectStandingSource,
};
use crate::broker::ports::{
    CustodyAdmission, CustodyAdmissionGrant, CustodyCallContext, CustodyMaterial, CustodyMaterialOutcome,
    CustodyMaterialRequest, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest,
};

/// An authority that has not been implemented. Every read fails closed.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableFacts;

impl InvocationEvidenceSource for UnavailableFacts {
    async fn acknowledgement(&self, _query: InvocationQuery) -> Result<InvocationEvidence, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl InvocationAuditSource for UnavailableFacts {
    async fn accepted(&self, _query: InvocationQuery) -> Result<AuditedInvocation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl ExecutorRegistry for UnavailableFacts {
    async fn registration(&self, _caller: &crate::ReleaseCaller) -> Result<ExecutorRegistration, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl GrantHistory for UnavailableFacts {
    async fn grant(&self, _reference: &ConnectionGrantRef) -> Result<GrantObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl ConnectionGrantStateSource for UnavailableFacts {
    async fn grant_state(&self, _reference: &ConnectionGrantRef) -> Result<ConnectionGrantRecord, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl PermitHistory for UnavailableFacts {
    async fn permit(&self, _reference: &PolicyRuleRef) -> Result<PermitObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl ConnectionPermissionStateSource for UnavailableFacts {
    async fn permission(&self, _reference: &PolicyRuleRef) -> Result<ConnectionPermissionRecord, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl EgressPolicySource for UnavailableFacts {
    async fn effective_egress(&self, _query: EgressQuery) -> Result<EgressObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl EgressPolicyRecordSource for UnavailableFacts {
    async fn effective(&self, _query: EgressQuery) -> Result<EgressPolicyRecord, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl ConnectionHistory for UnavailableFacts {
    async fn connection(&self, _reference: &ConnectionRef) -> Result<ConnectionObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }

    async fn release(&self, _reference: &ConnectorReleaseRef) -> Result<ReleaseObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }

    async fn app(&self, _reference: &ProviderAppRef) -> Result<AppObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl OwnerStandingSource for UnavailableFacts {
    async fn owner(&self, _query: OwnerQuery) -> Result<OwnerStanding, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl ProjectStandingSource for UnavailableFacts {
    async fn project_standing(&self, _query: &OwnerQuery) -> Result<ProjectStanding, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl AccountClaimSource for UnavailableFacts {
    async fn claim(&self, _query: AccountClaimQuery) -> Result<AccountClaimObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl ConnectionStandingSource for UnavailableFacts {
    async fn standing(
        &self,
        _tenant_id: &NodeId,
        _reference: &ConnectionRef,
    ) -> Result<ConnectionStanding, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

impl KeyPolicy for UnavailableFacts {
    type Error = AdmissionError;

    async fn recheck(&self, _request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        Err(AdmissionError::Unavailable)
    }
}

impl CustodyAdmission for UnavailableFacts {
    type Error = AdmissionError;

    async fn authorize(&self, _context: &CustodyCallContext) -> Result<CustodyAdmissionGrant, Self::Error> {
        Err(AdmissionError::Unavailable)
    }
}

impl CustodyMaterial for UnavailableFacts {
    type Error = AdmissionError;

    async fn acquire(&self, _request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        Err(AdmissionError::Unavailable)
    }
}
