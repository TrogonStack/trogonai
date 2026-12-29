use async_nats::jetstream;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ensure_bucket, ensure_stream};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamRead,
};
use trogon_team::tool_permission::ToolPermissionStreamId;
use trogon_team_service::TeamServiceError;

use super::config::{ToolPermissionStoreConfig, validate_history, validate_snapshots};
use super::subjects::{ToolPermissionSubjectError, ToolPermissionSubjects};

/// Tool-permission history store. Snapshots are provisioned but never trusted for reads.
#[derive(Clone)]
pub(crate) struct ToolPermissionJetStreamStore {
    inner: JetStreamStore<ToolPermissionSubjects>,
}

impl ToolPermissionJetStreamStore {
    pub(crate) async fn open(
        context: jetstream::Context,
        config: &ToolPermissionStoreConfig,
    ) -> Result<Self, TeamServiceError> {
        let required = config.stream_config();
        let events = ensure_stream(&context, required.clone())
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        validate_history(&required, &events.cached_info().config)?;
        let bucket = config.snapshot_config();
        let snapshots = ensure_bucket(&context, bucket.clone())
            .await
            .map_err(|_| TeamServiceError::Unavailable)?;
        validate_snapshots(&bucket, &snapshots.stream.cached_info().config)?;
        Ok(Self {
            inner: JetStreamStore::builder(context, events, snapshots).with_subject_resolver(config.subjects.clone()),
        })
    }

    /// A replacement stream can reuse an old position even with the same profile.
    pub(super) async fn check_history(&self) -> Result<(), TeamServiceError> {
        let stream = self.inner.events_stream();
        let pinned = stream.cached_info();
        let live = stream.get_info().await.map_err(|_| TeamServiceError::Unavailable)?;
        if pinned.created != live.created {
            return Err(TeamServiceError::Unavailable);
        }
        validate_history(&pinned.config, &live.config)
    }

    pub(crate) fn tenant(&self) -> &str {
        &self.inner.subject_resolver().tenant
    }
}

impl StreamRead<ToolPermissionStreamId> for ToolPermissionJetStreamStore {
    type Error = JetStreamStoreError<ToolPermissionSubjectError>;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, ToolPermissionStreamId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, ToolPermissionStreamId>,
        max: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream_bounded(request, max).await
    }
}

impl StreamAppend<ToolPermissionStreamId> for ToolPermissionJetStreamStore {
    type Error = JetStreamStoreError<ToolPermissionSubjectError>;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, ToolPermissionStreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.inner.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        self.inner.classify_append_failure(error)
    }
}
