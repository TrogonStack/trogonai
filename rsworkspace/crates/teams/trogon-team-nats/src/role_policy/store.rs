use async_nats::jetstream;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ensure_bucket, ensure_stream};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamRead,
};
use trogon_team::RolePolicyStreamId;
use trogonai_proto::teams::TenantId;

use super::{
    RolePolicyStoreConfig, RolePolicyStoreError, RolePolicySubjectError,
    profile::{validate_history, validate_snapshots},
};

/// Role-policy reads replay protected history. Snapshots never authorize grants.
#[derive(Clone)]
pub struct RolePolicyJetStreamStore {
    inner: JetStreamStore<super::subjects::RolePolicySubjects>,
}

impl RolePolicyJetStreamStore {
    pub async fn open(
        context: jetstream::Context,
        config: &RolePolicyStoreConfig,
    ) -> Result<Self, RolePolicyStoreError> {
        let required = config.stream_config();
        let events = ensure_stream(&context, required.clone()).await?;
        validate_history(&required, &events.cached_info().config)?;
        let bucket = config.snapshot_config();
        let snapshots = ensure_bucket(&context, bucket.clone()).await?;
        validate_snapshots(&bucket, &snapshots.stream.cached_info().config)?;
        Ok(Self {
            inner: JetStreamStore::builder(context, events, snapshots).with_subject_resolver(config.subjects.clone()),
        })
    }

    pub fn tenant(&self) -> &TenantId {
        &self.inner.subject_resolver().tenant
    }
}

impl StreamRead<RolePolicyStreamId> for RolePolicyJetStreamStore {
    type Error = JetStreamStoreError<RolePolicySubjectError>;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, RolePolicyStreamId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, RolePolicyStreamId>,
        max: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream_bounded(request, max).await
    }
}

impl StreamAppend<RolePolicyStreamId> for RolePolicyJetStreamStore {
    type Error = JetStreamStoreError<RolePolicySubjectError>;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, RolePolicyStreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.inner.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        self.inner.classify_append_failure(error)
    }
}
