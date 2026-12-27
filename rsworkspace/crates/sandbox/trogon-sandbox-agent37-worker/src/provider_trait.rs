use async_trait::async_trait;
use trogon_sandbox_contract::{LeaseId, LeaseRequest, ProviderKind, ProviderLease};
use trogon_sandbox_protocol::{Provider, ProviderError};

use crate::Agent37Provider;
use crate::Agent37ProviderError;

#[async_trait]
impl Provider for Agent37Provider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Agent37
    }

    async fn lease(&self, request: &LeaseRequest, lease_id: &LeaseId) -> Result<ProviderLease, ProviderError> {
        self.lease_inner(request, lease_id, None)
            .await
            .map_err(|error| match error {
                Agent37ProviderError::VaultBindingUnsupported(refused) => {
                    ProviderError::VaultBindingUnsupported(refused)
                }
                other => ProviderError::backend(other),
            })
    }

    async fn cancel(&self, lease_id: &LeaseId) -> Result<(), ProviderError> {
        self.release(lease_id).await.map_err(ProviderError::backend)
    }
}
