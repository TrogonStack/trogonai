use std::num::NonZeroU64;

use async_nats::jetstream;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ensure_bucket, ensure_stream};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, EventDecodeOutcome, ReadFrom, ReadStreamRequest,
    ReadStreamResponse, StreamAppend, StreamRead,
};
use trogon_team::{
    ChannelError, ChannelEvent, ChannelPrincipal, ChannelState, ChannelStreamId, MessagePosted, filter_visible_events,
};
use trogonai_proto::teams::TenantId;

use super::ChannelStoreError;
use super::config::ChannelStoreConfig;
use super::profile::{validate_history, validate_snapshots};
use super::subjects::{ChannelSubjectError, ChannelSubjects};

/// Channel reads replay protected history. Snapshots never authorize membership or visibility.
#[derive(Clone)]
pub struct ChannelJetStreamStore {
    inner: JetStreamStore<ChannelSubjects>,
}

/// One bounded page of posts visible to an authorized current member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleChannelPage {
    pub posts: Vec<MessagePosted>,
    pub revision: u64,
    pub cursor: u64,
    pub archived: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ChannelReadError {
    #[error("channel history exceeds the replay budget")]
    HistoryLimit,
    #[error(transparent)]
    Store(#[from] JetStreamStoreError<ChannelSubjectError>),
    #[error(transparent)]
    Channel(#[from] ChannelError),
}

impl ChannelJetStreamStore {
    pub async fn open(context: jetstream::Context, config: &ChannelStoreConfig) -> Result<Self, ChannelStoreError> {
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

    /// Independent bounded catch-up for a principal the trusted host already admitted.
    pub async fn read_visible(
        &self,
        channel: &ChannelStreamId,
        principal: &ChannelPrincipal,
        limit: NonZeroU64,
    ) -> Result<VisibleChannelPage, ChannelReadError> {
        let (state, events) = self.history(channel).await?;
        let cursor = state.cursor(principal).ok_or(ChannelError::NotMember)?;
        let posts = filter_visible_events(&state, principal, &events, None, limit.get().min(128) as usize)?
            .into_iter()
            .cloned()
            .collect();
        Ok(VisibleChannelPage {
            posts,
            cursor,
            revision: state.snapshot().revision.ok_or(ChannelError::MissingChannel)?,
            archived: state.snapshot().archived,
        })
    }

    /// Authoritative current membership and history for use inside the trusted host.
    pub async fn history(
        &self,
        channel: &ChannelStreamId,
    ) -> Result<(ChannelState, Vec<ChannelEvent>), ChannelReadError> {
        let response = self
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: channel,
                    from: ReadFrom::Beginning,
                },
                trogon_team::CHANNEL_HISTORY_LIMIT.get() + 1,
            )
            .await?;
        if response.events.len() as u64 > trogon_team::CHANNEL_HISTORY_LIMIT.get() {
            return Err(ChannelReadError::HistoryLimit);
        }
        let mut previous = None;
        let mut events = Vec::with_capacity(response.events.len());
        for event in &response.events {
            if event.stream_id() != channel.as_ref() || previous.is_some_and(|p| p >= event.stream_position) {
                return Err(ChannelError::WrongStream.into());
            }
            previous = Some(event.stream_position);
            match event.decode::<ChannelEvent>()? {
                EventDecodeOutcome::Decoded(decoded) => events.push(decoded),
                EventDecodeOutcome::Skipped => return Err(ChannelError::CorruptPayload.into()),
            }
        }
        if previous != response.current_position {
            return Err(ChannelError::CorruptPayload.into());
        }
        let state = ChannelState::replay(channel, &events)?;
        Ok((state, events))
    }
}

impl StreamRead<ChannelStreamId> for ChannelJetStreamStore {
    type Error = JetStreamStoreError<ChannelSubjectError>;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, ChannelStreamId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, ChannelStreamId>,
        max: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream_bounded(request, max).await
    }
}

impl StreamAppend<ChannelStreamId> for ChannelJetStreamStore {
    type Error = JetStreamStoreError<ChannelSubjectError>;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, ChannelStreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.inner.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        self.inner.classify_append_failure(error)
    }
}
