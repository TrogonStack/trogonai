//! Observe only Model Access events admitted by the measured guest. The
//! caller gets the final result from Session history, never guest stdout.
use super::Update;
use async_trait::async_trait;
use futures_util::StreamExt;
use std::sync::Arc;
use tokio::sync::mpsc;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_gateway::{CatalogEntry, HostProviderBackend, ManagedProviderRegistration};
use trogonai_harness_types::ModelId;

pub(super) struct Observed {
    pub backend: Arc<dyn HostProviderBackend>,
    pub updates: mpsc::Sender<Update>,
}

#[async_trait]
impl HostProviderBackend for Observed {
    fn managed_registration(&self) -> Result<Option<ManagedProviderRegistration>, ProviderError> {
        self.backend.managed_registration()
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.backend.models().await
    }

    async fn model_catalog(&self) -> Result<Vec<CatalogEntry>, ProviderError> {
        self.backend.model_catalog().await
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        let stream = self.backend.stream_admitted(request, admission).await?;
        let updates = self.updates.clone();
        Ok(Box::pin(stream.then(move |event| {
            let updates = updates.clone();
            async move {
                if let Ok(StreamEvent::Content(text)) = &event {
                    updates
                        .send(Update::Text(text.clone()))
                        .await
                        .map_err(|_| ProviderError::OutcomeUnknown("client disconnected".into()))?;
                }
                event
            }
        })))
    }
}
