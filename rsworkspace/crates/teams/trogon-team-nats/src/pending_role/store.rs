use async_nats::jetstream;
use futures::StreamExt as _;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ensure_bucket, ensure_stream};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamRead,
};

use super::PendingRoleError;
use super::config::{PendingRoleStoreConfig, validate_history, validate_snapshots};
use super::stream_id::PendingRoleStreamId;
use super::subjects::{PendingRoleSubjectError, PendingRoleSubjects};
use super::types::PendingRoleKey;

/// Pending-role history store. Snapshots are provisioned but never trusted for reads.
#[derive(Clone)]
pub(crate) struct PendingRoleJetStreamStore {
    inner: JetStreamStore<PendingRoleSubjects>,
}

impl PendingRoleJetStreamStore {
    pub(crate) async fn open(
        context: jetstream::Context,
        config: &PendingRoleStoreConfig,
    ) -> Result<Self, PendingRoleError> {
        let required = config.stream_config();
        let events = ensure_stream(&context, required.clone())
            .await
            .map_err(|_| PendingRoleError::Unavailable)?;
        validate_history(&required, &events.cached_info().config)?;
        let bucket = config.snapshot_config();
        let snapshots = ensure_bucket(&context, bucket.clone())
            .await
            .map_err(|_| PendingRoleError::Unavailable)?;
        validate_snapshots(&bucket, &snapshots.stream.cached_info().config)?;
        Ok(Self {
            inner: JetStreamStore::builder(context, events, snapshots).with_subject_resolver(config.subjects.clone()),
        })
    }

    /// Enumerates request keys under one project subject filter.
    ///
    /// Fails closed when more subjects exist than `limit`. Returned keys are sorted.
    pub(crate) async fn list_keys(&self, project: &str, limit: usize) -> Result<Vec<PendingRoleKey>, PendingRoleError> {
        if project.trim().is_empty() || project.trim() != project || project.chars().any(char::is_control) {
            return Err(PendingRoleError::Invalid);
        }
        let events = self.inner.events_stream();
        let current = events.get_info().await.map_err(|_| PendingRoleError::Unavailable)?;
        validate_history(&events.cached_info().config, &current.config)?;
        let filter = self.inner.subject_resolver().project_filter(project);
        let mut subjects = events
            .info_with_subjects(filter)
            .await
            .map_err(|_| PendingRoleError::Unavailable)?;
        let mut keys = Vec::new();
        while let Some(entry) = subjects.next().await {
            let (subject, _) = entry.map_err(|_| PendingRoleError::Unavailable)?;
            if keys.len() >= limit {
                return Err(PendingRoleError::Overflow);
            }
            let key = self
                .inner
                .subject_resolver()
                .key_from_subject(&subject, project)
                .map_err(|_| PendingRoleError::InvalidHistory)?;
            keys.push(key);
        }
        keys.sort();
        Ok(keys)
    }
}

impl StreamRead<PendingRoleStreamId> for PendingRoleJetStreamStore {
    type Error = JetStreamStoreError<PendingRoleSubjectError>;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, PendingRoleStreamId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, PendingRoleStreamId>,
        max: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream_bounded(request, max).await
    }
}

impl StreamAppend<PendingRoleStreamId> for PendingRoleJetStreamStore {
    type Error = JetStreamStoreError<PendingRoleSubjectError>;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, PendingRoleStreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.inner.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        self.inner.classify_append_failure(error)
    }
}
