use async_nats::jetstream;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ensure_bucket, ensure_stream};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamRead,
};
use trogon_team::input::InputStreamId;
use trogon_team_service::TeamServiceError;

use super::config::{InputStoreConfig, validate_history, validate_snapshots};
use super::subjects::{InputSubjectError, InputSubjects};

/// Input history store. Snapshots are provisioned but never trusted for reads.
#[derive(Clone)]
pub(crate) struct InputJetStreamStore {
    inner: JetStreamStore<InputSubjects>,
}

impl InputJetStreamStore {
    pub(crate) async fn open(context: jetstream::Context, config: &InputStoreConfig) -> Result<Self, TeamServiceError> {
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

    pub(crate) fn tenant(&self) -> &str {
        &self.inner.subject_resolver().tenant
    }
}

impl StreamRead<InputStreamId> for InputJetStreamStore {
    type Error = JetStreamStoreError<InputSubjectError>;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, InputStreamId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, InputStreamId>,
        max: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream_bounded(request, max).await
    }
}

impl StreamAppend<InputStreamId> for InputJetStreamStore {
    type Error = JetStreamStoreError<InputSubjectError>;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, InputStreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.inner.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        self.inner.classify_append_failure(error)
    }
}
