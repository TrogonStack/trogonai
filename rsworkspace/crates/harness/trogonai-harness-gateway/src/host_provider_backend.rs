use async_trait::async_trait;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamProvider,
};
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_types::ModelId;

use crate::{CatalogEntry, GatewayProvider};

/// Backend contract whose implementation owns credentials and wire serialization.
#[async_trait]
pub trait HostProviderBackend: Send + Sync {
    /// Models available through this credential-owning backend.
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError>;

    /// What each of those models can do. A backend without a catalog
    /// describes none, which leaves guests with only what a model's name says.
    async fn model_catalog(&self) -> Result<Vec<CatalogEntry>, ProviderError> {
        Ok(Vec::new())
    }

    /// Serializes, admits, and starts one turn without exposing credentials.
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError>;
}

#[async_trait]
impl<T: HttpTransport> HostProviderBackend for GatewayProvider<T> {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        StreamProvider::models(self).await
    }

    async fn model_catalog(&self) -> Result<Vec<CatalogEntry>, ProviderError> {
        GatewayProvider::model_catalog(self).await
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        GatewayProvider::stream_admitted(self, request, admission).await
    }
}
