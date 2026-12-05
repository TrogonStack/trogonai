use trogonai_proto::secrets::broker::v1alpha1::{AcquisitionFailure, AcquisitionStatus};

use super::{AcquisitionPort, AdmissionError, AdmittedInvocation};
use crate::acquisition::VerifiedCredential;

/// Why a broker-only acquisition produced no usable credential.
#[derive(Clone, Debug)]
pub enum AcquisitionRefusal {
    /// The broker accepted work but did not release material on this path.
    Pending(AcquisitionStatus),
    /// The broker refused the acquisition.
    Refused(AcquisitionFailure),
}

impl std::fmt::Display for AcquisitionRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending(_) => f.write_str("credential acquisition is pending"),
            Self::Refused(_) => f.write_str("credential acquisition was refused"),
        }
    }
}

impl std::error::Error for AcquisitionRefusal {}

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
    pub async fn acquire(
        &self,
        invocation: &AdmittedInvocation,
    ) -> Result<VerifiedCredential, BrokerOnlyAcquisitionError<P::Error>> {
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
