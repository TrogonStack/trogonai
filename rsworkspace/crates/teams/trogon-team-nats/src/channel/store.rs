use std::num::NonZeroU64;

use async_nats::jetstream;
use futures::StreamExt as _;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ensure_bucket, ensure_stream};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, EventDecodeOutcome, ReadFrom, ReadStreamRequest,
    ReadStreamResponse, StreamAppend, StreamPosition, StreamRead,
};
use trogon_team::{
    ChannelError, ChannelEvent, ChannelPrincipal, ChannelScope, ChannelState, ChannelStreamId, MessagePosted,
    filter_visible_events,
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

#[derive(Debug, thiserror::Error)]
pub enum ChannelListError {
    #[error("cannot inspect channel subjects")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("channel event history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<ChannelStoreError>),
    #[error("channel list subject is invalid")]
    Subject,
    #[error("channel list scope is invalid")]
    InvalidScope,
    #[error("channel listing exceeds the caller bound")]
    Overflow,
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
        self.read_visible_after(channel, principal, None, limit).await
    }

    /// Continues a [`Self::read_visible`] page without advancing the durable cursor.
    ///
    /// Pass the last post revision as `after`. Each page checks the current
    /// membership and skips posts through the latest join or saved cursor,
    /// even when `after` is older. An empty page ends the current backlog.
    pub async fn read_visible_after(
        &self,
        channel: &ChannelStreamId,
        principal: &ChannelPrincipal,
        after: Option<u64>,
        limit: NonZeroU64,
    ) -> Result<VisibleChannelPage, ChannelReadError> {
        let (state, events) = self.history(channel).await?;
        let cursor = state.cursor(principal).ok_or(ChannelError::NotMember)?;
        let mut posts: Vec<_> =
            filter_visible_events(&state, principal, &events, after, limit.get().min(128) as usize)?
                .into_iter()
                .cloned()
                .collect();
        // A visible reply may refer to a post from before the reader joined.
        for post in &mut posts {
            post.reply_to = post.reply_to.take().filter(|id| {
                state
                    .posted(id)
                    .is_some_and(|parent| state.is_visible_to(principal, parent.revision))
            });
        }
        Ok(VisibleChannelPage {
            posts,
            cursor,
            revision: state.snapshot().revision.ok_or(ChannelError::MissingChannel)?,
            archived: state.snapshot().archived,
        })
    }

    /// Enumerates created channel IDs under one project/team subject filter.
    ///
    /// Fails closed when more subjects exist than `limit`. Returned IDs are sorted
    /// and restricted to those strictly after `after` when a cursor is supplied.
    pub async fn list_channels(
        &self,
        project: &str,
        team: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>, ChannelListError> {
        ChannelScope::new(self.tenant().value.as_str(), project, team, "channel")
            .map_err(|_| ChannelListError::InvalidScope)?;
        let events = self.inner.events_stream();
        let current = events.get_info().await?;
        validate_history(&events.cached_info().config, &current.config)
            .map_err(|error| ChannelListError::UnsafeHistory(Box::new(error)))?;
        let filter = self.inner.subject_resolver().team_filter(project, team);
        let mut subjects = events.info_with_subjects(filter).await?;
        let mut channels = Vec::new();
        while let Some(entry) = subjects.next().await {
            let (subject, _) = entry?;
            if channels.len() >= limit {
                return Err(ChannelListError::Overflow);
            }
            let channel = self
                .inner
                .subject_resolver()
                .channel_from_subject(&subject, project, team)
                .map_err(|_| ChannelListError::Subject)?;
            channels.push(channel);
        }
        channels.sort();
        Ok(channels
            .into_iter()
            .filter(|channel| after.is_none_or(|cursor| channel.as_str() > cursor))
            .collect())
    }

    /// Authoritative current membership and history for use inside the trusted host.
    pub async fn history(
        &self,
        channel: &ChannelStreamId,
    ) -> Result<(ChannelState, Vec<ChannelEvent>), ChannelReadError> {
        let loaded = self.load_history(channel).await?;
        Ok((loaded.state, loaded.events))
    }

    /// Returns the source and successor states only when both channels exist in the same
    /// tenant/project/team and the successor's first JetStream message was
    /// created strictly later than the source's in this events stream.
    ///
    /// Creation order is the immutable global sequence of each channel's first
    /// message, so concurrent rotations cannot form cycles by name. Missing
    /// channels, same identity, scope mismatch, and wrong order return
    /// [`None`]. Corrupt or over-budget histories stay hard errors. The host
    /// still checks successor revision, room, and open status.
    pub async fn rotation_states(
        &self,
        source: &ChannelStreamId,
        successor: &ChannelStreamId,
    ) -> Result<Option<(ChannelState, ChannelState)>, ChannelReadError> {
        if source == successor || !same_team_scope(source, successor) {
            return Ok(None);
        }
        let source_history = self.load_history(source).await?;
        let successor_history = self.load_history(successor).await?;
        let (Some(source_first), Some(successor_first)) =
            (source_history.first_sequence, successor_history.first_sequence)
        else {
            return Ok(None);
        };
        if successor_first <= source_first {
            return Ok(None);
        }
        Ok(Some((source_history.state, successor_history.state)))
    }

    async fn load_history(&self, channel: &ChannelStreamId) -> Result<LoadedChannelHistory, ChannelReadError> {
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
        let first_sequence = response.events.first().map(|event| event.stream_position);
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
        Ok(LoadedChannelHistory {
            state,
            events,
            first_sequence,
        })
    }
}

fn same_team_scope(left: &ChannelStreamId, right: &ChannelStreamId) -> bool {
    let left = left.scope();
    let right = right.scope();
    left.tenant_id == right.tenant_id && left.project_id == right.project_id && left.team_id == right.team_id
}

struct LoadedChannelHistory {
    state: ChannelState,
    events: Vec<ChannelEvent>,
    first_sequence: Option<StreamPosition>,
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
