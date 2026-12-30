use std::collections::BTreeMap;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogon_decider::{Evolve, StateSnapshot};

use super::ChannelError;
use super::constants::{CHANNEL_HISTORY_LIMIT, CHANNEL_POST_CAPACITY_LOW_MAX, CHANNEL_RECOVERY_LIMIT};
use super::domain::{ChannelPrincipal, ChannelScope, ChannelStreamId, IdempotencyKey, MessageId, SealedPayloadRef};
use super::events::{ChannelEvent, MessagePosted};
use super::recovery::{ChannelRecoveryAction, ChannelRecoveryEvent, ChannelRecoveryState};

/// Coarse remaining-post band for a created, open channel.
///
/// Uses the same reserve as post admission without publishing a member count.
/// [`ChannelPostCapacity::Low`] means between 1 and [`CHANNEL_POST_CAPACITY_LOW_MAX`]
/// additional posts would still be admitted with no intervening leave, cursor, join, or
/// archive command. [`ChannelPostCapacity::Exhausted`] means zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelPostCapacity {
    /// More than [`CHANNEL_POST_CAPACITY_LOW_MAX`] additional posts still fit.
    Available,
    /// Between 1 and [`CHANNEL_POST_CAPACITY_LOW_MAX`] inclusive additional posts still fit.
    Low,
    /// No additional post would be admitted under the current reserve.
    Exhausted,
}

/// Prospective append and the exit capacity it must leave free after it lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HistoryAdmission<'a> {
    Post,
    Join,
    Archive,
    Cursor {
        principal: &'a ChannelPrincipal,
        cursor: u64,
    },
    Leave,
}

/// Persisted replay of one channel history. Default is no history.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelStateSnapshot {
    pub scope: Option<ChannelScope>,
    pub revision: Option<u64>,
    pub archived: bool,
    /// Same-team successor recorded by rotation. Absent on legacy archives and open channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor_channel_id: Option<String>,
    /// Active members and the revision of their current join.
    pub members: BTreeMap<ChannelPrincipal, u64>,
    /// Durable per-reader cursor (last fully read channel revision).
    pub cursors: BTreeMap<ChannelPrincipal, u64>,
    /// Accepted posts keyed by message id.
    pub posts: BTreeMap<MessageId, PostedMeta>,
    /// Dedup keys to the accepted message id and payload digest.
    pub dedup: BTreeMap<ChannelPrincipal, BTreeMap<IdempotencyKey, DedupRecord>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostedMeta {
    pub revision: u64,
    pub sender: ChannelPrincipal,
    pub payload: SealedPayloadRef,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DedupRecord {
    pub message_id: MessageId,
    pub payload: SealedPayloadRef,
    pub reply_to: Option<MessageId>,
    pub mentions: Vec<ChannelPrincipal>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct ChannelState(ChannelStateSnapshot);

impl StateSnapshot for ChannelState {
    type Payload = ChannelStateSnapshot;
}

impl From<ChannelStateSnapshot> for ChannelState {
    fn from(value: ChannelStateSnapshot) -> Self {
        Self(value)
    }
}

impl AsRef<ChannelStateSnapshot> for ChannelState {
    fn as_ref(&self) -> &ChannelStateSnapshot {
        &self.0
    }
}

impl ChannelState {
    /// Verifies the external stream binding even for a history containing only creation.
    pub fn replay(stream: &ChannelStreamId, events: &[ChannelEvent]) -> Result<Self, ChannelError> {
        let state = events.iter().try_fold(Self::default(), Self::evolve)?;
        if !events.is_empty() && state.0.scope.as_ref() != Some(stream.scope()) {
            return Err(ChannelError::WrongStream);
        }
        Ok(state)
    }

    pub fn snapshot(&self) -> &ChannelStateSnapshot {
        &self.0
    }

    /// Immutable successor channel id after a successful rotation.
    pub fn successor_channel_id(&self) -> Option<&str> {
        self.0.successor_channel_id.as_deref()
    }

    pub fn is_member(&self, principal: &ChannelPrincipal) -> bool {
        self.0.members.contains_key(principal)
    }

    pub fn join_revision(&self, principal: &ChannelPrincipal) -> Option<u64> {
        self.0.members.get(principal).copied()
    }

    pub fn cursor(&self, principal: &ChannelPrincipal) -> Option<u64> {
        self.0.cursors.get(principal).copied()
    }

    pub fn posted(&self, id: &MessageId) -> Option<&PostedMeta> {
        self.0.posts.get(id)
    }

    /// Remaining post headroom as a coarse band for a created, open, valid channel.
    ///
    /// Returns [`None`] when the channel is missing, archived, or lacks a revision. Otherwise
    /// uses the same dynamic leave/catch-up/archive reserve that gates the next post
    /// admission.
    pub fn post_capacity(&self) -> Option<ChannelPostCapacity> {
        if self.0.archived {
            return None;
        }
        self.0.scope.as_ref()?;
        let current = self.0.revision?;
        let Some(next) = current.checked_add(1) else {
            return Some(ChannelPostCapacity::Exhausted);
        };
        let reserved_after = self.reserved_after(HistoryAdmission::Post, next);
        let max_next = CHANNEL_HISTORY_LIMIT.get().saturating_sub(reserved_after);
        let remaining = max_next.saturating_sub(current);
        Some(match remaining {
            0 => ChannelPostCapacity::Exhausted,
            1..=CHANNEL_POST_CAPACITY_LOW_MAX => ChannelPostCapacity::Low,
            _ => ChannelPostCapacity::Available,
        })
    }

    /// A post is visible only while the reader holds a current membership that began before it.
    pub fn is_visible_to(&self, principal: &ChannelPrincipal, post_revision: u64) -> bool {
        self.0
            .members
            .get(principal)
            .is_some_and(|joined| post_revision > *joined)
    }

    pub(super) fn require_missing(&self) -> Result<(), ChannelError> {
        if self.0 == ChannelStateSnapshot::default() {
            Ok(())
        } else {
            Err(ChannelError::AlreadyCreated)
        }
    }

    pub(super) fn require_open(&self, stream: &ChannelStreamId) -> Result<&ChannelScope, ChannelError> {
        let scope = self.0.scope.as_ref().ok_or(ChannelError::MissingChannel)?;
        if scope != stream.scope() {
            return Err(ChannelError::WrongStream);
        }
        if self.0.archived {
            return Err(ChannelError::Archived);
        }
        Ok(scope)
    }

    /// Successor must share tenant/project/team and differ by channel id.
    pub(super) fn require_compatible_successor(
        source: &ChannelScope,
        successor: &ChannelStreamId,
    ) -> Result<(), ChannelError> {
        Self::require_successor_channel_id(source, &successor.scope().channel_id)?;
        let succ = successor.scope();
        if succ.tenant_id != source.tenant_id || succ.project_id != source.project_id || succ.team_id != source.team_id
        {
            return Err(ChannelError::InvalidSuccessor);
        }
        Ok(())
    }

    fn require_successor_channel_id(source: &ChannelScope, successor_channel_id: &str) -> Result<(), ChannelError> {
        let Ok(candidate) = ChannelScope::new(
            source.tenant_id.as_str(),
            source.project_id.as_str(),
            source.team_id.as_str(),
            successor_channel_id,
        ) else {
            return Err(ChannelError::InvalidSuccessor);
        };
        if candidate.channel_id == source.channel_id {
            return Err(ChannelError::InvalidSuccessor);
        }
        Ok(())
    }

    fn revision(&self, scope: &ChannelScope) -> Result<u64, ChannelError> {
        if self.0.scope.as_ref() != Some(scope) {
            return Err(ChannelError::WrongStream);
        }
        self.0.revision.ok_or(ChannelError::InvalidSnapshot)
    }

    pub(super) fn next_revision(
        &self,
        stream: &ChannelStreamId,
        expected: NonZeroU64,
        admission: HistoryAdmission<'_>,
    ) -> Result<u64, ChannelError> {
        let current = self.revision(stream.scope())?;
        if current != expected.get() {
            return Err(ChannelError::StaleRevision);
        }
        let next = current.checked_add(1).ok_or(ChannelError::InvalidRevision)?;
        let reserved_after = self.reserved_after(admission, next);
        let max_next = CHANNEL_HISTORY_LIMIT.get().saturating_sub(reserved_after);
        if next > max_next {
            return Err(ChannelError::HistoryLimit);
        }
        Ok(next)
    }

    /// Slots that must remain after `next` so every remaining member can catch up and leave,
    /// and an open channel can still archive. Leave itself uses zero so histories already inside
    /// the reserve can still exit up to the hard ceiling.
    fn reserved_after(&self, admission: HistoryAdmission<'_>, next: u64) -> u64 {
        match admission {
            HistoryAdmission::Leave => 0,
            HistoryAdmission::Archive => {
                self.exit_reserve(self.0.members.len() as u64, self.latest_post_revision(), None, true)
            }
            HistoryAdmission::Post => self.exit_reserve(self.0.members.len() as u64, Some(next), None, self.0.archived),
            HistoryAdmission::Join => {
                let members = (self.0.members.len() as u64).saturating_add(1);
                self.exit_reserve(members, self.latest_post_revision(), None, self.0.archived)
            }
            HistoryAdmission::Cursor { principal, cursor } => self.exit_reserve(
                self.0.members.len() as u64,
                self.latest_post_revision(),
                Some((principal, cursor)),
                self.0.archived,
            ),
        }
    }

    fn exit_reserve(
        &self,
        member_count: u64,
        latest_post: Option<u64>,
        cursor_override: Option<(&ChannelPrincipal, u64)>,
        archived: bool,
    ) -> u64 {
        let catchups = self
            .0
            .members
            .iter()
            .filter(|entry| {
                let principal = entry.0;
                let joined_at = *entry.1;
                let cursor = cursor_override
                    .filter(|(who, _)| *who == principal)
                    .map(|(_, cursor)| cursor)
                    .or_else(|| self.0.cursors.get(principal).copied())
                    .unwrap_or(joined_at);
                latest_post.is_some_and(|post| post > joined_at && post > cursor)
            })
            .count() as u64;
        let archive_slot = u64::from(!archived);
        member_count.saturating_add(catchups).saturating_add(archive_slot)
    }

    fn latest_post_revision(&self) -> Option<u64> {
        self.0.posts.values().map(|post| post.revision).max()
    }

    fn require_next(&self, scope: &ChannelScope, revision: u64) -> Result<(), ChannelError> {
        let next = self
            .revision(scope)?
            .checked_add(1)
            .ok_or(ChannelError::InvalidRevision)?;
        if revision > CHANNEL_HISTORY_LIMIT.get() {
            return Err(ChannelError::HistoryLimit);
        }
        if revision != next {
            return Err(ChannelError::InvalidRevision);
        }
        Ok(())
    }

    pub(super) fn require_member(&self, principal: &ChannelPrincipal) -> Result<u64, ChannelError> {
        self.0.members.get(principal).copied().ok_or(ChannelError::NotMember)
    }

    pub(super) fn require_absent_member(&self, principal: &ChannelPrincipal) -> Result<(), ChannelError> {
        if self.0.members.contains_key(principal) {
            Err(ChannelError::AlreadyMember)
        } else {
            Ok(())
        }
    }

    pub(super) fn prepare_post(
        &self,
        sender: &ChannelPrincipal,
        message_id: &MessageId,
        dedup_key: &IdempotencyKey,
        payload: &SealedPayloadRef,
        reply_to: Option<&MessageId>,
        mentions: &[ChannelPrincipal],
    ) -> Result<(), ChannelError> {
        self.require_member(sender)?;
        if payload.locator().trim().is_empty() || payload.locator().len() > 1024 {
            return Err(ChannelError::InvalidPayloadRef);
        }
        if let Some(existing) = self.0.dedup.get(sender).and_then(|keys| keys.get(dedup_key)) {
            let same = existing.message_id == *message_id
                && existing.payload == *payload
                && existing.reply_to.as_ref() == reply_to
                && existing.mentions == mentions;
            return Err(if same {
                ChannelError::AlreadyAccepted
            } else {
                ChannelError::IdempotencyConflict
            });
        }
        if self.0.posts.contains_key(message_id) {
            return Err(ChannelError::DuplicateMessageId);
        }
        self.validate_references(sender, reply_to, mentions)
    }

    /// Validate the intended audience and reply before reserving vault capacity.
    pub fn validate_references(
        &self,
        sender: &ChannelPrincipal,
        reply_to: Option<&MessageId>,
        mentions: &[ChannelPrincipal],
    ) -> Result<(), ChannelError> {
        self.require_member(sender)?;
        if mentions.len() > 128
            || mentions
                .iter()
                .enumerate()
                .any(|(i, mention)| !self.is_member(mention) || mentions[..i].contains(mention))
        {
            return Err(ChannelError::InvalidMention);
        }
        if let Some(reply) = reply_to {
            let meta = self.0.posts.get(reply).ok_or(ChannelError::InvalidReply)?;
            if !self.is_visible_to(sender, meta.revision) {
                return Err(ChannelError::InvalidReply);
            }
        }
        Ok(())
    }

    pub(super) fn validate_cursor(&self, principal: &ChannelPrincipal, cursor: u64) -> Result<(), ChannelError> {
        let joined = self.require_member(principal)?;
        let current = self.0.revision.ok_or(ChannelError::InvalidSnapshot)?;
        let previous = self.0.cursors.get(principal).copied().unwrap_or(joined);
        if cursor < joined || cursor < previous || cursor > current {
            return Err(ChannelError::InvalidCursor);
        }
        Ok(())
    }

    /// Frozen legacy base at exactly [`CHANNEL_HISTORY_LIMIT`], before recovery projection.
    pub(super) fn require_frozen_base(&self, stream: &ChannelStreamId) -> Result<&ChannelScope, ChannelError> {
        let scope = self.0.scope.as_ref().ok_or(ChannelError::MissingChannel)?;
        if scope != stream.scope() {
            return Err(ChannelError::WrongStream);
        }
        match self.0.revision {
            Some(revision) if revision == CHANNEL_HISTORY_LIMIT.get() => Ok(scope),
            Some(_) => Err(ChannelError::InvalidRevision),
            None => Err(ChannelError::InvalidSnapshot),
        }
    }

    /// Projects recovery events onto a frozen base without quadratic re-fold of prior history.
    ///
    /// Rejects wrong scope, non-monotone or out-of-range revisions, joins/posts (absent by type),
    /// duplicate exits, archive/successor overwrites, non-final cursor advances, and self/cross-scope
    /// successors. Ordinary [`Self::replay`] still refuses revisions beyond [`CHANNEL_HISTORY_LIMIT`].
    pub fn with_recovery(
        self,
        stream: &ChannelStreamId,
        events: &[ChannelRecoveryEvent],
    ) -> Result<Self, ChannelError> {
        let recovery = events
            .iter()
            .try_fold(ChannelRecoveryState::default(), ChannelRecoveryState::evolve)?;
        self.project_recovery(stream, &recovery)
    }

    /// Read-only prepare for one recovery action against an already projected channel state.
    ///
    /// Shares validation with recovery commit so hosts can refuse before appending.
    pub fn admit_recovery(
        &self,
        stream: &ChannelStreamId,
        expected: NonZeroU64,
        action: &ChannelRecoveryAction,
    ) -> Result<(), ChannelError> {
        let scope = self.0.scope.as_ref().ok_or(ChannelError::MissingChannel)?;
        if scope != stream.scope() {
            return Err(ChannelError::WrongStream);
        }
        let current = self.0.revision.ok_or(ChannelError::InvalidSnapshot)?;
        if current != expected.get() {
            return Err(ChannelError::StaleRevision);
        }
        if current < CHANNEL_HISTORY_LIMIT.get() {
            return Err(ChannelError::InvalidRevision);
        }
        let next = current.checked_add(1).ok_or(ChannelError::InvalidRevision)?;
        if next > CHANNEL_HISTORY_LIMIT.get() + CHANNEL_RECOVERY_LIMIT.get() {
            return Err(ChannelError::HistoryLimit);
        }
        match action {
            ChannelRecoveryAction::Archive => self.require_open(stream).map(|_| ()),
            ChannelRecoveryAction::Rotate(successor) => {
                self.require_open(stream)?;
                if self.0.successor_channel_id.is_some() {
                    return Err(ChannelError::InvalidSuccessor);
                }
                Self::require_compatible_successor(scope, successor)
            }
            ChannelRecoveryAction::Leave(principal) => self.require_member(principal).map(|_| ()),
            ChannelRecoveryAction::Advance(principal, cursor) => {
                self.validate_recovery_cursor(principal, *cursor, self.latest_post_revision())
            }
        }
    }

    /// Applies a folded recovery overlay onto a frozen base in one pass (no event re-walk).
    pub(super) fn project_recovery(
        self,
        stream: &ChannelStreamId,
        recovery: &ChannelRecoveryState,
    ) -> Result<Self, ChannelError> {
        self.require_frozen_base(stream)?;
        if let Some(scope) = recovery.scope()
            && scope != stream.scope()
        {
            return Err(ChannelError::WrongStream);
        }
        let mut projected = self;
        // Validate every advance, including advances followed by a departure.
        // The immutable base means all readers see the same final post or none.
        let last_post = projected.latest_post_revision();
        for (principal, cursor) in recovery.advanced() {
            projected.validate_recovery_cursor(principal, *cursor, last_post)?;
            projected.0.cursors.insert(principal.clone(), *cursor);
        }
        for principal in recovery.left() {
            if projected.0.members.remove(principal).is_none() {
                return Err(ChannelError::NotMember);
            }
            projected.0.cursors.remove(principal);
        }
        if recovery.archived() {
            if projected.0.archived {
                return Err(ChannelError::Archived);
            }
            projected.0.archived = true;
        }
        if let Some(successor) = recovery.successor_channel_id() {
            if projected.0.successor_channel_id.is_some() {
                return Err(ChannelError::InvalidSuccessor);
            }
            let scope = projected.0.scope.as_ref().ok_or(ChannelError::MissingChannel)?;
            Self::require_successor_channel_id(scope, successor)?;
            projected.0.successor_channel_id = Some(successor.to_owned());
            projected.0.archived = true;
        }
        projected.0.revision = Some(recovery.revision());
        Ok(projected)
    }

    fn validate_recovery_cursor(
        &self,
        principal: &ChannelPrincipal,
        cursor: u64,
        last_post: Option<u64>,
    ) -> Result<(), ChannelError> {
        let joined = self.require_member(principal)?;
        let previous = self.cursor(principal).ok_or(ChannelError::InvalidSnapshot)?;
        if cursor <= joined || cursor <= previous || Some(cursor) != last_post {
            return Err(ChannelError::InvalidCursor);
        }
        Ok(())
    }
}

impl Evolve<ChannelEvent> for ChannelState {
    type Error = ChannelError;

    fn evolve(mut self, event: &ChannelEvent) -> Result<Self, ChannelError> {
        match event {
            ChannelEvent::Created(created) => {
                self.require_missing()?;
                created.scope.validate()?;
                if created.revision != 1 {
                    return Err(ChannelError::InvalidRevision);
                }
                self.0.scope = Some(created.scope.clone());
                self.0.revision = Some(created.revision);
            }
            ChannelEvent::Joined(joined) => {
                self.require_next(&joined.scope, joined.revision)?;
                if self.0.archived {
                    return Err(ChannelError::Archived);
                }
                self.require_absent_member(&joined.principal)?;
                self.0.members.insert(joined.principal.clone(), joined.revision);
                self.0.cursors.insert(joined.principal.clone(), joined.revision);
                self.0.revision = Some(joined.revision);
            }
            ChannelEvent::Left(left) => {
                self.require_next(&left.scope, left.revision)?;
                self.require_member(&left.principal)?;
                self.0.members.remove(&left.principal);
                self.0.cursors.remove(&left.principal);
                self.0.revision = Some(left.revision);
            }
            ChannelEvent::Archived(archived) => {
                self.require_next(&archived.scope, archived.revision)?;
                if self.0.archived {
                    return Err(ChannelError::Archived);
                }
                self.0.archived = true;
                self.0.revision = Some(archived.revision);
            }
            ChannelEvent::Rotated(rotated) => {
                self.require_next(&rotated.scope, rotated.revision)?;
                if self.0.archived {
                    return Err(ChannelError::Archived);
                }
                Self::require_successor_channel_id(&rotated.scope, &rotated.successor_channel_id)?;
                self.0.archived = true;
                self.0.successor_channel_id = Some(rotated.successor_channel_id.clone());
                self.0.revision = Some(rotated.revision);
            }
            ChannelEvent::Posted(posted) => {
                self.require_next(&posted.scope, posted.revision)?;
                if self.0.archived {
                    return Err(ChannelError::Archived);
                }
                self.prepare_post(
                    &posted.sender,
                    &posted.message_id,
                    &posted.dedup_key,
                    &posted.payload,
                    posted.reply_to.as_ref(),
                    &posted.mentions,
                )?;
                self.0.posts.insert(
                    posted.message_id.clone(),
                    PostedMeta {
                        revision: posted.revision,
                        sender: posted.sender.clone(),
                        payload: posted.payload.clone(),
                    },
                );
                self.0.dedup.entry(posted.sender.clone()).or_default().insert(
                    posted.dedup_key.clone(),
                    DedupRecord {
                        message_id: posted.message_id.clone(),
                        payload: posted.payload.clone(),
                        reply_to: posted.reply_to.clone(),
                        mentions: posted.mentions.clone(),
                    },
                );
                self.0.revision = Some(posted.revision);
            }
            ChannelEvent::CursorAdvanced(advanced) => {
                self.require_next(&advanced.scope, advanced.revision)?;
                self.validate_cursor(&advanced.principal, advanced.cursor)?;
                self.0.cursors.insert(advanced.principal.clone(), advanced.cursor);
                self.0.revision = Some(advanced.revision);
            }
        }
        Ok(self)
    }
}

/// Keeps only posts the principal may see under their current membership floor.
pub fn filter_visible_events<'a>(
    state: &ChannelState,
    principal: &ChannelPrincipal,
    events: impl IntoIterator<Item = &'a ChannelEvent>,
    after_cursor: Option<u64>,
    limit: usize,
) -> Result<Vec<&'a MessagePosted>, ChannelError> {
    let joined = state.require_member(principal)?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let cursor = after_cursor
        .unwrap_or(joined)
        .max(state.cursor(principal).unwrap_or(joined));
    let mut out = Vec::new();
    for event in events {
        let Some(posted) = event.as_posted() else {
            continue;
        };
        if posted.revision <= joined || posted.revision <= cursor {
            continue;
        }
        if state.snapshot().scope.as_ref() != Some(&posted.scope)
            || !state.posted(&posted.message_id).is_some_and(|meta| {
                meta.revision == posted.revision && meta.sender == posted.sender && meta.payload == posted.payload
            })
        {
            return Err(ChannelError::WrongStream);
        }
        if !state.is_visible_to(principal, posted.revision) {
            continue;
        }
        out.push(posted);
        if out.len() == limit {
            break;
        }
    }
    Ok(out)
}
