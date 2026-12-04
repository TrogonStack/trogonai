use async_trait::async_trait;

use crate::{ComposedComponent, PublishError, PublishedImage, Publisher};

/// Puts a composed component where the host can pull it from.
#[async_trait]
pub trait ImagePublisher: Send + Sync {
    async fn publish(&self, repository: &str, component: &ComposedComponent) -> Result<PublishedImage, PublishError>;
}

#[async_trait]
impl ImagePublisher for Publisher {
    async fn publish(&self, repository: &str, component: &ComposedComponent) -> Result<PublishedImage, PublishError> {
        Publisher::publish(self, repository, component).await
    }
}
