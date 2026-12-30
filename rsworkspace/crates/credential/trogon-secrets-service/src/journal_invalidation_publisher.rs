//! Publication boundary for journal custody. Production requires a protected publisher.

use async_trait::async_trait;
use std::sync::Arc;
pub(crate) use trogon_key_custody::journal_invalidation::{
    JournalInvalidationPublisher, JournalInvalidationPublisherError as JournalInvalidationPublishError,
};
use trogon_sealing::SeriesId;

#[async_trait]
pub(crate) trait JournalInvalidationPublish: Send + Sync {
    async fn publish_key_use_denied(&self, series: &SeriesId) -> Result<u64, JournalInvalidationPublishError>;
}

pub(crate) type JournalInvalidationSink = Arc<dyn JournalInvalidationPublish>;

#[async_trait]
impl JournalInvalidationPublish for JournalInvalidationPublisher {
    async fn publish_key_use_denied(&self, series: &SeriesId) -> Result<u64, JournalInvalidationPublishError> {
        JournalInvalidationPublisher::publish_key_use_denied(self, series).await
    }
}

#[cfg(test)]
pub(crate) struct NoJournalInvalidation;

#[cfg(test)]
#[async_trait]
impl JournalInvalidationPublish for NoJournalInvalidation {
    async fn publish_key_use_denied(&self, _: &SeriesId) -> Result<u64, JournalInvalidationPublishError> {
        Ok(1)
    }
}
