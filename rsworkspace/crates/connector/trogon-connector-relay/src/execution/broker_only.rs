use trogonai_proto::policy::connection_permissions::v1alpha1::WorkloadPurpose;
use trogonai_proto::secrets::broker::v1alpha1::{AcquisitionFailure, AcquisitionStatus};

use super::{AcquisitionPort, AdmissionError, AdmittedHttpBinding, AdmittedInvocation};
use crate::acquisition::VerifiedCredential;

/// Why a broker-only acquisition produced no usable credential.
#[derive(Clone, Debug, thiserror::Error)]
pub enum AcquisitionRefusalError {
    /// The broker accepted work but did not release material on this path.
    #[error("credential acquisition is pending")]
    Pending(AcquisitionStatus),
    /// The broker refused the acquisition.
    #[error("credential acquisition was refused")]
    Refused(AcquisitionFailure),
}

pub use AcquisitionRefusalError as AcquisitionRefusal;

/// The exclusive acquisition path for a broker-enabled binding.
///
/// There is deliberately no legacy `ResolveForTrustedUse` fallback. A broker
/// status, refusal, transport failure, or missing admission proof fails
/// closed.
#[derive(Clone, Debug)]
pub struct BrokerOnlyAcquisition<P> {
    port: P,
}

impl<P> BrokerOnlyAcquisition<P> {
    pub const fn new(port: P) -> Self {
        Self { port }
    }

    pub const fn port(&self) -> &P {
        &self.port
    }
}

impl<P> BrokerOnlyAcquisition<P>
where
    P: AcquisitionPort,
{
    pub(super) async fn for_http_binding(
        &self,
        binding: &AdmittedHttpBinding,
        invocation: &AdmittedInvocation,
    ) -> Result<Option<VerifiedCredential>, BrokerOnlyAcquisitionError<P::Error>> {
        if binding.is_storage_redirect() {
            return Ok(None);
        }
        self.acquire(invocation).await.map(Some)
    }

    pub async fn acquire(
        &self,
        invocation: &AdmittedInvocation,
    ) -> Result<VerifiedCredential, BrokerOnlyAcquisitionError<P::Error>> {
        if let Some(workload) = invocation.workload_use()
            && workload.purpose == WorkloadPurpose::FileImport
            && workload.provider_account.is_none()
        {
            return Err(AdmissionError::MissingCredentialRole.into());
        }
        let request = invocation.to_request();
        match self
            .port
            .acquire(request)
            .await
            .map_err(BrokerOnlyAcquisitionError::Transport)?
        {
            crate::acquisition::AcquisitionOutcome::Credential(credential) => Ok(credential),
            crate::acquisition::AcquisitionOutcome::Status(status) => Err(AcquisitionRefusal::Pending(status).into()),
            crate::acquisition::AcquisitionOutcome::Failure(failure) => {
                Err(AcquisitionRefusal::Refused(failure).into())
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BrokerOnlyAcquisitionError<E>
where
    E: std::error::Error + 'static,
{
    #[error("admitted invocation is invalid")]
    Admission(#[from] AdmissionError),
    #[error("broker acquisition transport failed")]
    Transport(#[source] E),
    #[error("broker released no credential")]
    NoCredential(#[from] AcquisitionRefusal),
}
