use std::future::Future;
use std::sync::Arc;

use trogonai_credential_broker_proto::v1alpha1::AcquireCredentialRequest;

use crate::acquisition::{AcquisitionOutcome, BrokerAcquisitionClient};

/// The only acquisition route available to relay/MCP execution.
///
/// The request is fully typed. There is no secret, key, host, scope, or reply
/// key parameter, so an implementation cannot be asked to resolve an
/// arbitrary caller-selected value.
pub trait AcquisitionPort: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn acquire(
        &self,
        request: AcquireCredentialRequest,
    ) -> impl Future<Output = Result<AcquisitionOutcome, Self::Error>> + Send;
}

impl<P: AcquisitionPort> AcquisitionPort for Arc<P> {
    type Error = P::Error;

    fn acquire(
        &self,
        request: AcquireCredentialRequest,
    ) -> impl Future<Output = Result<AcquisitionOutcome, Self::Error>> + Send {
        self.as_ref().acquire(request)
    }
}

impl<N> AcquisitionPort for BrokerAcquisitionClient<N>
where
    N: trogon_nats::RequestClient,
{
    type Error = crate::acquisition::AcquisitionClientError<N::RequestError>;

    async fn acquire(&self, request: AcquireCredentialRequest) -> Result<AcquisitionOutcome, Self::Error> {
        self.acquire(&request).await
    }
}
