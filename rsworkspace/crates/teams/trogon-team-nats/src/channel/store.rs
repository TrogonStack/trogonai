use std::num::NonZeroU64;

use async_nats::jetstream;
use futures::StreamExt as _;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, StreamSubjectResolver, ensure_bucket, ensure_stream};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, EventDecode, EventDecodeOutcome, ReadFrom,
    ReadStreamRequest, ReadStreamResponse, StreamAppend, StreamPosition, StreamRead,
};
use trogon_team::{
    CHANNEL_HISTORY_LIMIT, CHANNEL_RECOVERY_LIMIT, ChannelError, ChannelEvent, ChannelPrincipal, ChannelRecoveryEvent,
    ChannelRecoveryId, ChannelScope, ChannelState, ChannelStreamId, MessagePosted, filter_visible_events,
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
    #[error("channel history is not a frozen full base")]
    NotFrozen,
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
    ///
    /// Full bases (exactly [`CHANNEL_HISTORY_LIMIT`]) project recovery before access.
    pub async fn history(
        &self,
        channel: &ChannelStreamId,
    ) -> Result<(ChannelState, Vec<ChannelEvent>), ChannelReadError> {
        let loaded = self.load_history(channel).await?;
        Ok((loaded.state, loaded.events))
    }

    /// Immutable base state for a channel that filled the ordinary history budget.
    ///
    /// Returns the unrecovered base only when the durable subject holds exactly
    /// [`CHANNEL_HISTORY_LIMIT`] events. Host recovery commands need that frozen
    /// snapshot; anything else fails closed.
    pub async fn frozen_history(&self, channel: &ChannelStreamId) -> Result<ChannelState, ChannelReadError> {
        let loaded = self.load_base_history(channel).await?;
        if loaded.events.len() as u64 != CHANNEL_HISTORY_LIMIT.get() {
            return Err(ChannelReadError::NotFrozen);
        }
        // CommandExecution replays recovery events for its write precondition.
        // Only fetch the first position here. JetStream orders the subject
        // by global sequence, so every subsequent event also follows the base.
        let tip = loaded.tip_sequence.ok_or(ChannelError::CorruptPayload)?;
        let id = ChannelRecoveryId::new(channel.clone());
        let first = self
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: &id,
                    from: ReadFrom::Beginning,
                },
                1,
            )
            .await?;
        match (first.events.first(), first.current_position) {
            (None, None) => {}
            (Some(event), Some(last))
                if event.stream_id() == id.as_ref() && event.stream_position > tip && event.stream_position <= last => {
            }
            _ => return Err(ChannelError::WrongStream.into()),
        }
        Ok(loaded.state)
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
        let mut loaded = self.load_base_history(channel).await?;
        if loaded.events.len() as u64 == CHANNEL_HISTORY_LIMIT.get() {
            let tip = loaded.tip_sequence.ok_or(ChannelError::CorruptPayload)?;
            let recovery = self.load_recovery_events(channel, tip).await?;
            loaded.state = loaded.state.with_recovery(channel, &recovery)?;
        }
        Ok(loaded)
    }

    async fn load_base_history(&self, channel: &ChannelStreamId) -> Result<LoadedChannelHistory, ChannelReadError> {
        let response = StreamRead::<ChannelStreamId>::read_stream_bounded(
            self,
            ReadStreamRequest {
                stream_id: channel,
                from: ReadFrom::Beginning,
            },
            CHANNEL_HISTORY_LIMIT.get() + 1,
        )
        .await?;
        let first_sequence = response.events.first().map(|event| event.stream_position);
        let tip_sequence = response.current_position;
        let events = decode_history(channel.as_ref(), response, CHANNEL_HISTORY_LIMIT, None)?;
        let state = ChannelState::replay(channel, &events)?;
        Ok(LoadedChannelHistory {
            state,
            events,
            first_sequence,
            tip_sequence,
        })
    }

    async fn load_recovery_events(
        &self,
        channel: &ChannelStreamId,
        after: StreamPosition,
    ) -> Result<Vec<ChannelRecoveryEvent>, ChannelReadError> {
        let recovery_id = ChannelRecoveryId::new(channel.clone());
        let response = StreamRead::<ChannelRecoveryId>::read_stream_bounded(
            self,
            ReadStreamRequest {
                stream_id: &recovery_id,
                from: ReadFrom::Beginning,
            },
            CHANNEL_RECOVERY_LIMIT.get() + 1,
        )
        .await?;
        decode_history(recovery_id.as_ref(), response, CHANNEL_RECOVERY_LIMIT, Some(after))
    }
}

fn decode_history<E: EventDecode<Error = ChannelError>>(
    id: &str,
    response: ReadStreamResponse,
    limit: NonZeroU64,
    after: Option<StreamPosition>,
) -> Result<Vec<E>, ChannelReadError> {
    if response.events.len() as u64 > limit.get() {
        return Err(ChannelReadError::HistoryLimit);
    }
    if response.events.last().map(|event| event.stream_position) != response.current_position {
        return Err(ChannelError::CorruptPayload.into());
    }
    let mut previous = after;
    let mut events = Vec::with_capacity(response.events.len());
    for event in response.events {
        if event.stream_id() != id || previous.is_some_and(|p| p >= event.stream_position) {
            return Err(ChannelError::WrongStream.into());
        }
        previous = Some(event.stream_position);
        match event.decode::<E>()? {
            EventDecodeOutcome::Decoded(decoded) => events.push(decoded),
            EventDecodeOutcome::Skipped => return Err(ChannelError::CorruptPayload.into()),
        }
    }
    Ok(events)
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
    tip_sequence: Option<StreamPosition>,
}

impl<Id> StreamRead<Id> for ChannelJetStreamStore
where
    Id: std::fmt::Display + Send + Sync,
    ChannelSubjects: StreamSubjectResolver<Id, Error = ChannelSubjectError>,
{
    type Error = JetStreamStoreError<ChannelSubjectError>;

    async fn read_stream(&self, request: ReadStreamRequest<'_, Id>) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, Id>,
        max: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream_bounded(request, max).await
    }
}

impl<Id> StreamAppend<Id> for ChannelJetStreamStore
where
    Id: std::fmt::Display + Send + Sync,
    ChannelSubjects: StreamSubjectResolver<Id, Error = ChannelSubjectError>,
{
    type Error = JetStreamStoreError<ChannelSubjectError>;

    async fn append_stream(&self, request: AppendStreamRequest<'_, Id>) -> Result<AppendStreamResponse, Self::Error> {
        self.inner.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        StreamAppend::<Id>::classify_append_failure(&self.inner, error)
    }
}
