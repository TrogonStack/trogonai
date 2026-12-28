use async_nats::jetstream;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ensure_bucket, ensure_stream};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamRead,
};

use super::ControlError;
use super::config::{ControlStoreConfig, validate_history, validate_snapshots};
use super::stream_id::ControlStreamId;
use super::subjects::{ControlSubjectError, ControlSubjects};

/// Control history store. Snapshots are provisioned but never trusted for reads.
#[derive(Clone)]
pub(crate) struct ControlJetStreamStore {
    inner: JetStreamStore<ControlSubjects>,
}

impl ControlJetStreamStore {
    pub(crate) async fn open(context: jetstream::Context, config: &ControlStoreConfig) -> Result<Self, ControlError> {
        let required = config.stream_config();
        let events = ensure_stream(&context, required.clone())
            .await
            .map_err(|_| ControlError::Unavailable)?;
        validate_history(&required, &events.cached_info().config)?;
        let bucket = config.snapshot_config();
        let snapshots = ensure_bucket(&context, bucket.clone())
            .await
            .map_err(|_| ControlError::Unavailable)?;
        validate_snapshots(&bucket, &snapshots.stream.cached_info().config)?;
        Ok(Self {
            inner: JetStreamStore::builder(context, events, snapshots).with_subject_resolver(config.subjects.clone()),
        })
    }
}

impl StreamRead<ControlStreamId> for ControlJetStreamStore {
    type Error = JetStreamStoreError<ControlSubjectError>;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, ControlStreamId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, ControlStreamId>,
        max: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream_bounded(request, max).await
    }
}

impl StreamAppend<ControlStreamId> for ControlJetStreamStore {
    type Error = JetStreamStoreError<ControlSubjectError>;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, ControlStreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.inner.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        self.inner.classify_append_failure(error)
    }
}
