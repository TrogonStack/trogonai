use std::future::Future;

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProvisioningRef;
use trogonai_credential_broker_proto::material::v1alpha1::StaticCandidateReservation;
use trogonai_credential_broker_proto::provisioning::v1alpha1::{
    QualificationStatus, QualifiedConnection, qualification_status,
};

use super::UnavailableStaticAuthority;

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticQualificationError {
    #[error("the qualification service is unavailable")]
    Unavailable,
    #[error("the qualification receipt is inconsistent with the requested operation")]
    Integrity,
}

#[derive(Clone, Debug, PartialEq)]
pub enum QualificationOutcome {
    Qualified(Box<QualifiedConnection>),
    Pending,
    OutcomeUnknown,
    Failed,
}

impl QualificationOutcome {
    pub fn classify(
        status: QualificationStatus,
        requested: &ProvisioningRef,
    ) -> Result<Self, StaticQualificationError> {
        if status.provisioning.as_option() != Some(requested) {
            return Err(StaticQualificationError::Integrity);
        }
        Ok(match status.result {
            Some(qualification_status::Result::Qualified(qualified)) => Self::Qualified(qualified),
            Some(qualification_status::Result::Pending(_)) => Self::Pending,
            Some(qualification_status::Result::OutcomeUnknown(_)) => Self::OutcomeUnknown,
            Some(qualification_status::Result::Failed(_)) => Self::Failed,
            None => Self::OutcomeUnknown,
        })
    }
}

/// The existing ConnectionQualificationService contract.
///
/// `qualify` must be idempotent for the exact `ProvisioningRef`; a caller
/// first checks `get` after a lost reply and never repeats an uncertain
/// provider probe.
pub trait StaticConnectionQualification: Send + Sync {
    fn get(
        &self,
        provisioning: &ProvisioningRef,
    ) -> impl Future<Output = Result<Option<QualificationStatus>, StaticQualificationError>> + Send;

    fn qualify(
        &self,
        provisioning: &ProvisioningRef,
        reservation: &StaticCandidateReservation,
    ) -> impl Future<Output = Result<QualificationStatus, StaticQualificationError>> + Send;
}

impl StaticConnectionQualification for UnavailableStaticAuthority {
    async fn get(
        &self,
        _provisioning: &ProvisioningRef,
    ) -> Result<Option<QualificationStatus>, StaticQualificationError> {
        Err(StaticQualificationError::Unavailable)
    }

    async fn qualify(
        &self,
        _provisioning: &ProvisioningRef,
        _reservation: &StaticCandidateReservation,
    ) -> Result<QualificationStatus, StaticQualificationError> {
        Err(StaticQualificationError::Unavailable)
    }
}
