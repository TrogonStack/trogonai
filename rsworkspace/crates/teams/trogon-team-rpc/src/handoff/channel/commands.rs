use std::num::NonZeroU64;

use buffa::Message;
use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, CommandId, Decider, EventDecode, EventEncode, EventIdentity,
    EventType, ReplayLimit, StreamAppend, StreamRead,
};
use trogon_team::{
    AdvanceReaderCursor, ArchiveChannel, CHANNEL_HISTORY_LIMIT, CHANNEL_RECOVERY_LIMIT, ChannelError, ChannelEvent,
    ChannelPostCapacity, ChannelPrincipal, ChannelRecoveryAction, ChannelScope, ChannelState, ChannelStreamId,
    CreateChannel, IdempotencyKey, JoinChannel, LeaveChannel, MessageId, PostToChannel, RecoverChannel, RotateChannel,
    filter_visible_events,
};
use trogon_team_nats::{ChannelJetStreamStore, ChannelListError, ChannelReadError, ChannelVaultError};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams as wire;

use super::{
    super::constants::{CHANNEL_PAGE_LIMIT, CHANNEL_SCAN_LIMIT},
    Actor, Channels,
    page::{PageMode, parse_page, take_page},
    request::{Action, Request},
};

fn rejected(reason: ChannelError) -> Error {
    match reason {
        ChannelError::MissingChannel => Error::NotFound,
        ChannelError::NotMember | ChannelError::WrongStream => Error::Denied,
        ChannelError::AlreadyCreated
        | ChannelError::AlreadyMember
        | ChannelError::Archived
        | ChannelError::StaleRevision
        | ChannelError::IdempotencyConflict
        | ChannelError::AlreadyAccepted
        | ChannelError::DuplicateMessageId => Error::Conflict,
        ChannelError::HistoryLimit => Error::HistoryLimit,
        _ => Error::InvalidInput,
    }
}

fn unavailable(reason: ChannelReadError) -> Error {
    match reason {
        ChannelReadError::NotFrozen => Error::Conflict,
        ChannelReadError::HistoryLimit => Error::HistoryLimit,
        ChannelReadError::Channel(_) => Error::InvalidHistory,
        ChannelReadError::Store(_) => Error::Unavailable,
    }
}

fn listing(reason: ChannelListError) -> Error {
    match reason {
        ChannelListError::Overflow => Error::HistoryLimit,
        ChannelListError::InvalidScope => Error::InvalidInput,
        ChannelListError::Subject | ChannelListError::UnsafeHistory(_) => Error::InvalidHistory,
        ChannelListError::StreamInfo(_) => Error::Unavailable,
    }
}

/// Count visible posts from replay metadata without opening sealed payloads.
pub(super) fn count_unread_posts(state: &ChannelState, member: &ChannelPrincipal) -> Result<Option<u32>, Error> {
    let Some(joined) = state.join_revision(member) else {
        return Ok(None);
    };
    let cursor = state.cursor(member).ok_or(Error::InvalidHistory)?;
    let snapshot = state.snapshot();
    if cursor < joined || cursor > snapshot.revision.ok_or(Error::InvalidHistory)? {
        return Err(Error::InvalidHistory);
    }
    let count = snapshot.posts.values().filter(|post| post.revision > cursor).count();
    Ok(Some(u32::try_from(count).map_err(|_| Error::InvalidHistory)?))
}

macro_rules! revision_reply {
    ($response:ident, $operation:expr) => {{
        let revision = $operation.await?;
        wire::$response {
            revision: Some(revision),
        }
        .encode_to_vec()
    }};
}

impl Channels {
    async fn commit<C>(&self, actor: &Actor, command: C) -> Result<u64, Error>
    where
        C: Decider<StreamId = ChannelStreamId, State = ChannelState, Event = ChannelEvent, DecideError = ChannelError>
            + Sync,
    {
        let state = self.persist(actor, command, CHANNEL_HISTORY_LIMIT).await?;
        state.snapshot().revision.ok_or(Error::InvalidHistory)
    }

    async fn persist<C>(&self, actor: &Actor, command: C, limit: NonZeroU64) -> Result<C::State, Error>
    where
        C: Decider<DecideError = ChannelError> + Sync,
        C::State: Send,
        C::StreamId: std::fmt::Display + Sync,
        C::Event: Clone
            + EventIdentity
            + EventEncode<Error = ChannelError>
            + EventDecode<Error = ChannelError>
            + EventType<Error = ChannelError>,
        ChannelJetStreamStore: StreamRead<C::StreamId> + StreamAppend<C::StreamId>,
    {
        let result = CommandExecution::new(&self.store, &command)
            .with_principal(actor.principal.clone())
            .with_replay_limit(ReplayLimit::new(limit))
            .execute()
            .await
            .map_err(|e| match e {
                CommandError::Decide(reason) => rejected(reason),
                CommandError::PreconditionConflict(_) => Error::Conflict,
                CommandError::Append(source)
                    if StreamAppend::<C::StreamId>::classify_append_failure(&self.store, &source)
                        == AppendFailure::WriteConflict =>
                {
                    Error::Conflict
                }
                CommandError::ReplayLimitExceeded(_) => Error::HistoryLimit,
                CommandError::ReadStream(_) | CommandError::Append(_) | CommandError::Overloaded(_) => {
                    Error::Unavailable
                }
                _ => Error::InvalidHistory,
            })?;
        Ok(result.state)
    }

    // An expected revision selects the history to check. Only an actual full
    // base history can authorize recovery. Neither path can write to the other.
    async fn change(
        &self,
        actor: &Actor,
        stream: ChannelStreamId,
        expected: NonZeroU64,
        action: ChannelRecoveryAction,
    ) -> Result<u64, Error> {
        if expected >= CHANNEL_HISTORY_LIMIT {
            let base = self.store.frozen_history(&stream).await.map_err(unavailable)?;
            let command = RecoverChannel::new(stream, base, expected, action);
            return Ok(self.persist(actor, command, CHANNEL_RECOVERY_LIMIT).await?.revision());
        }
        match action {
            ChannelRecoveryAction::Archive => self.commit(actor, ArchiveChannel::new(stream, expected)).await,
            ChannelRecoveryAction::Rotate(successor) => {
                self.commit(actor, RotateChannel::new(stream, expected, successor))
                    .await
            }
            ChannelRecoveryAction::Leave(member) => {
                self.commit(actor, LeaveChannel::new(stream, expected, member)).await
            }
            ChannelRecoveryAction::Advance(member, cursor) => {
                self.commit(actor, AdvanceReaderCursor::new(stream, expected, member, cursor))
                    .await
            }
        }
    }

    // The named-channel gate covers both reads and the conditional source append.
    async fn prepare_rotation(
        &self,
        stream: &ChannelStreamId,
        expected: NonZeroU64,
        successor_id: String,
    ) -> Result<(ChannelRecoveryAction, NonZeroU64), Error> {
        let source = stream.scope();
        let scope = ChannelScope::new(&source.tenant_id, &source.project_id, &source.team_id, successor_id)
            .map_err(rejected)?;
        let successor = ChannelStreamId::try_from(scope).map_err(rejected)?;
        if &successor == stream {
            return Err(Error::InvalidInput);
        }
        let (source, target) = self
            .store
            .rotation_states(stream, &successor)
            .await
            .map_err(unavailable)?
            .ok_or(Error::Conflict)?;
        if !matches!(
            target.post_capacity(),
            Some(ChannelPostCapacity::Available | ChannelPostCapacity::Low)
        ) {
            return Err(Error::Conflict);
        }
        let revision = target
            .snapshot()
            .revision
            .and_then(NonZeroU64::new)
            .ok_or(Error::InvalidHistory)?;
        let action = ChannelRecoveryAction::Rotate(successor.clone());
        if expected >= CHANNEL_HISTORY_LIMIT {
            source.admit_recovery(stream, expected, &action).map_err(rejected)?;
        } else {
            RotateChannel::new(stream.clone(), expected, successor)
                .admit(&source)
                .map_err(rejected)?;
        }
        Ok((action, revision))
    }

    pub(super) async fn execute(&self, actor: &Actor, request: Request) -> Result<Vec<u8>, Error> {
        let (stream, action) = match request {
            Request::List {
                project,
                team,
                page_size,
                after_channel_id,
            } => {
                return Ok(self
                    .list(actor, &project, &team, page_size, after_channel_id)
                    .await?
                    .encode_to_vec());
            }
            Request::Named { stream, action } => (stream, action),
        };
        Ok(match action {
            Action::Create => revision_reply!(CreateChannelResponse, self.commit(actor, CreateChannel::new(stream))),
            Action::Join(expected) => revision_reply!(
                JoinChannelResponse,
                self.commit(actor, JoinChannel::new(stream, expected, actor.member.clone()))
            ),
            Action::Leave(expected) => revision_reply!(
                LeaveChannelResponse,
                self.change(
                    actor,
                    stream,
                    expected,
                    ChannelRecoveryAction::Leave(actor.member.clone())
                )
            ),
            Action::Archive(expected) => revision_reply!(
                ArchiveChannelResponse,
                self.change(actor, stream, expected, ChannelRecoveryAction::Archive)
            ),
            Action::PrepareRotation { expected, successor_id } => {
                let (_, revision) = self.prepare_rotation(&stream, expected, successor_id).await?;
                wire::PrepareChannelRotationResponse {
                    revision: Some(expected.get()),
                    successor_revision: Some(revision.get()),
                }
                .encode_to_vec()
            }
            Action::Rotate {
                expected,
                successor_id,
                successor_revision,
            } => {
                let (action, revision) = self.prepare_rotation(&stream, expected, successor_id).await?;
                if revision != successor_revision {
                    return Err(Error::Conflict);
                }
                revision_reply!(RotateChannelResponse, self.change(actor, stream, expected, action))
            }
            Action::Advance(expected, cursor) => revision_reply!(
                AdvanceReaderCursorResponse,
                self.change(
                    actor,
                    stream,
                    expected,
                    ChannelRecoveryAction::Advance(actor.member.clone(), cursor)
                )
            ),
            Action::Read(limit, after_revision) => self
                .read(&stream, &actor.member, limit, after_revision)
                .await?
                .encode_to_vec(),
            Action::Post(expected, request) => self.post(actor, stream, expected, *request).await?.encode_to_vec(),
        })
    }

    async fn list(
        &self,
        actor: &Actor,
        project: &str,
        team: &str,
        page_size: Option<u32>,
        after_channel_id: Option<String>,
    ) -> Result<wire::ListChannelsResponse, Error> {
        let tenant = self.store.tenant().value.as_str();
        let mode = parse_page(tenant, project, team, page_size, after_channel_id)?;
        let (ids, next_after_channel_id) = match mode {
            PageMode::Legacy => {
                let ids = self
                    .store
                    .list_channels(project, team, None, CHANNEL_PAGE_LIMIT)
                    .await
                    .map_err(listing)?;
                (ids, None)
            }
            PageMode::Keyset {
                page_size,
                after_channel_id,
            } => {
                // Store discovery is already sorted and exclusive-after filtered.
                // Scan farther than one page, then replay only the bounded slice.
                let ids = self
                    .store
                    .list_channels(project, team, after_channel_id.as_deref(), CHANNEL_SCAN_LIMIT)
                    .await
                    .map_err(listing)?;
                let page = take_page(ids, page_size);
                (page.channel_ids, page.next_after_channel_id)
            }
        };
        let mut channels = Vec::with_capacity(ids.len());
        for channel_id in ids {
            let scope = ChannelScope::new(tenant, project, team, &channel_id).map_err(|_| Error::InvalidInput)?;
            let stream = ChannelStreamId::try_from(scope).map_err(|_| Error::InvalidInput)?;
            let (state, _) = self.store.history(&stream).await.map_err(unavailable)?;
            let revision = state.snapshot().revision.ok_or(Error::NotFound)?;
            channels.push(wire::ChannelSummary {
                channel_id: Some(channel_id),
                revision: Some(revision),
                joined: Some(state.is_member(&actor.member)),
                archived: Some(state.snapshot().archived),
                unread_posts: count_unread_posts(&state, &actor.member)?,
            });
        }
        Ok(wire::ListChannelsResponse {
            channels,
            next_after_channel_id,
        })
    }

    async fn read(
        &self,
        stream: &ChannelStreamId,
        member: &ChannelPrincipal,
        limit: usize,
        after_revision: Option<u64>,
    ) -> Result<wire::ReadChannelResponse, Error> {
        let (state, events) = self.store.history(stream).await.map_err(unavailable)?;
        let revision = state.snapshot().revision.ok_or(Error::NotFound)?;
        let mut page = wire::ReadChannelResponse {
            revision: Some(revision),
            archived: Some(state.snapshot().archived),
            joined: Some(state.is_member(member)),
            cursor: state.cursor(member),
            posts: vec![],
            post_capacity: None,
            successor_channel_id: state.successor_channel_id().map(str::to_owned),
            recovery_available: (revision >= CHANNEL_HISTORY_LIMIT.get()).then_some(true),
        };
        if !state.is_member(member) {
            return Ok(page);
        }
        page.post_capacity = state.post_capacity().map(|band| match band {
            ChannelPostCapacity::Available => wire::ChannelPostCapacity::Available.into(),
            ChannelPostCapacity::Low => wire::ChannelPostCapacity::Low.into(),
            ChannelPostCapacity::Exhausted => wire::ChannelPostCapacity::Exhausted.into(),
        });
        // Keep even mention-heavy pages below the default broker payload
        // limit. The reader advances only through the last post returned.
        // after_revision continues a catch-up page without mutating the cursor.
        let mut remaining = 512 * 1024u32;
        for post in filter_visible_events(&state, member, &events, after_revision, limit).map_err(rejected)? {
            let text = self
                .vault
                .read(stream, &post.sender, &post.message_id, &post.payload)
                .await
                .map_err(|_| Error::Unavailable)?;
            let item = wire::ChannelPost {
                revision: Some(post.revision),
                message_id: Some(post.message_id.as_str().to_owned()),
                sender: Some(post.sender.as_str().to_owned()),
                text: Some(text),
                reply_to: post
                    .reply_to
                    .as_ref()
                    .filter(|id| {
                        state
                            .posted(id)
                            .is_some_and(|parent| state.is_visible_to(member, parent.revision))
                    })
                    .map(|id| id.as_str().to_owned()),
                mentions: post.mentions.iter().map(|m| m.as_str().to_owned()).collect(),
            };
            let Some(next) = remaining.checked_sub(item.encoded_len() + 5) else {
                break;
            };
            remaining = next;
            page.posts.push(item);
        }
        Ok(page)
    }

    async fn post(
        &self,
        actor: &Actor,
        stream: ChannelStreamId,
        expected: NonZeroU64,
        request: wire::PostToChannelRequest,
    ) -> Result<wire::PostToChannelResponse, Error> {
        let text = request
            .text
            .filter(|s| !s.trim().is_empty() && s.len() <= 2048)
            .ok_or(Error::InvalidInput)?;
        let key = IdempotencyKey::new(request.request_id.ok_or(Error::InvalidInput)?).map_err(rejected)?;
        let reply = request.reply_to.map(MessageId::new).transpose().map_err(rejected)?;
        let mentions = request
            .mentions
            .into_iter()
            .map(ChannelPrincipal::new)
            .collect::<Result<Vec<_>, _>>()
            .map_err(rejected)?;
        let member = &actor.member;
        let (state, _) = self.store.history(&stream).await.map_err(unavailable)?;
        let current = state.snapshot().revision.ok_or(Error::NotFound)?;
        if !state.is_member(member) {
            return Err(Error::Denied);
        }
        if let Some(prior) = state.snapshot().dedup.get(member).and_then(|keys| keys.get(&key)) {
            let post = state.posted(&prior.message_id).ok_or(Error::InvalidHistory)?;
            if expected.get().checked_add(1) != Some(post.revision)
                || !state.is_visible_to(member, post.revision)
                || prior.reply_to != reply
                || prior.mentions != mentions
                || self
                    .vault
                    .read(&stream, member, &prior.message_id, &prior.payload)
                    .await
                    .map_err(|_| Error::Unavailable)?
                    != text
            {
                return Err(Error::Conflict);
            }
            return Ok(wire::PostToChannelResponse {
                revision: Some(post.revision),
                message_id: Some(prior.message_id.as_str().to_owned()),
            });
        }
        if state.snapshot().archived || current != expected.get() {
            return Err(Error::Conflict);
        }
        PostToChannel::admit(&state, &stream, expected).map_err(rejected)?;
        state
            .validate_references(member, reply.as_ref(), &mentions)
            .map_err(rejected)?;
        // The same request can recover a sealed payload after an interrupted append.
        let identity = serde_json::to_vec(&("team.channel.post", stream.as_ref(), member.as_str(), key.as_str()))
            .map_err(|_| Error::InvalidInput)?;
        let id = CommandId::derive(&uuid::Uuid::NAMESPACE_OID, &identity)
            .as_uuid()
            .simple()
            .to_string();
        let message = MessageId::new(&id).map_err(rejected)?;
        let payload = self
            .vault
            .seal(&stream, member, &message, &text)
            .await
            .map_err(|e| match e {
                ChannelVaultError::Conflict => Error::Conflict,
                _ => Error::Unavailable,
            })?;
        let command = PostToChannel::new(stream, expected, member.clone(), message, key, payload, reply, mentions);
        let revision = self.commit(actor, command).await?;
        Ok(wire::PostToChannelResponse {
            revision: Some(revision),
            message_id: Some(id),
        })
    }
}
