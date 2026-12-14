//! Durable per-recipient attention state.
//!
//! Source observations come from the authorized Board feed. The inbox records
//! only attention facts; reads re-check issue and comment visibility, and
//! acknowledgement never mutates the source issue, triage, approval or task.

use crate::{
    Store,
    access::Caller,
    board_id,
    clock::clock_ms,
    feed::{Cursor, EventFilter, Feed, FeedPayload},
    issues::work::{WorkKind, WorkState},
};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::Principal,
    inbox::{
        AcknowledgeInbox, AdvanceInboxScan, DismissInbox, InboxError, InboxItem, InboxOwner, InboxReasonKind,
        InboxState, ObserveInbox, ReasonContext, RetractInboxReview, ReviewObservation, ScheduleInboxReminder,
        SnoozeInbox, SuppressInboxReminder, SurfaceInboxReminder,
    },
    thread::ThreadChangeCase,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};
use trogonai_proto::board::inbox::v1;

const SCAN_PAGE: usize = 256;

mod triage;

/// Per-scan lookup cache. Read paths still re-check current visibility; this
/// only avoids reloading the same issue and subscription for every feed event.
#[derive(Default)]
struct InboxSyncLookups {
    readable_issues: HashSet<String>,
    subscriptions: HashMap<String, Option<Cursor>>,
}

impl InboxSyncLookups {
    async fn can_read_issue(&mut self, store: &Store, board: &str, caller: &Caller, id: &str) -> bool {
        if self.readable_issues.contains(id) {
            return true;
        }
        let readable = store.get_issue(board, caller, id).await.is_ok();
        if readable {
            self.readable_issues.insert(id.to_owned());
        }
        readable
    }

    async fn subscribed_after(
        &mut self,
        store: &Store,
        board: &str,
        caller: &Caller,
        issue_id: &str,
        sequence: u64,
    ) -> bool {
        let floor = if let Some(floor) = self.subscriptions.get(issue_id) {
            floor.clone()
        } else {
            let floor = store.subscription_floor(board, caller, issue_id).await.ok().flatten();
            self.subscriptions.insert(issue_id.to_owned(), floor.clone());
            floor
        };
        floor
            .and_then(|floor| floor.position(board).ok())
            .is_some_and(|floor| sequence > floor)
    }

    fn clear(&mut self) {
        self.readable_issues.clear();
        self.subscriptions.clear();
    }
}

struct ScopedInboxCommand<'a, C> {
    key: &'a str,
    command: &'a C,
}

#[allow(
    clippy::disallowed_methods,
    reason = "runtime scopes each inbox command to its recipient stream before execution"
)]
impl<C> Decider for ScopedInboxCommand<'_, C>
where
    C: Decider<State = InboxState, Event = v1::InboxEvent, DecideError = InboxError>,
{
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = C::WRITE_PRECONDITION;

    fn stream_id(&self) -> &str {
        self.key
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "scoped command dispatch must delegate to the wrapped decider"
    )]
    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match C::decide(state, command.command)? {
            Decision::Events(events) => Ok(Decision::Events(events)),
            Decision::Act(_) => Err(InboxError::Invalid("inbox act intent")),
            _ => Err(InboxError::Invalid("inbox decision")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxReasonView {
    pub kind: String,
    pub source_id: String,
    pub actor: String,
    pub comment_id: Option<String>,
    pub cursor: String,
    pub preview: String,
    pub occurred_at_ms: u64,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItemView {
    pub issue_id: String,
    pub issue_number: u64,
    pub title: String,
    pub revision: u64,
    pub unread: bool,
    pub active_unread: bool,
    pub dismissed: bool,
    pub snooze_until_ms: Option<u64>,
    pub preview: String,
    pub link: String,
    pub thread_id: String,
    pub comment_id: Option<String>,
    pub reasons: Vec<InboxReasonView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxView {
    pub unread_count: u64,
    pub items: Vec<InboxItemView>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct InboxReadOptions {
    pub include_read: bool,
    pub include_snoozed: bool,
    pub include_dismissed: bool,
    pub limit: usize,
}

/// Narrow integration point for Triage's pending reviewer requests.
#[derive(Clone, Debug)]
pub struct PendingReviewRequest {
    pub board: String,
    pub issue_id: String,
    pub recipient: InboxOwner,
    pub source_id: String,
    pub revision: u64,
    pub requested_by: String,
    pub preview: String,
}

fn owner(caller: &Caller) -> InboxOwner {
    InboxOwner {
        principal: caller.access.principal.clone(),
        profile: caller.profile.clone(),
        actor: caller.actor(),
    }
}

/// Stable recipient key. Principal kind is part of identity so a person and a
/// workload with the same id never share unread state.
pub fn inbox_recipient_key(board: &str, recipient: &InboxOwner) -> Result<String> {
    board_id(board)?;
    let (kind, id) = match &recipient.principal {
        Principal::Person(id) => ("person", id.as_str()),
        Principal::Workload(id) => ("workload", id.as_str()),
    };
    let binding = serde_json::to_vec(&(board, kind, id, &recipient.profile, &recipient.actor))?;
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(binding)))
}

fn key_for(board: &str, recipient: &InboxOwner) -> Result<String> {
    inbox_recipient_key(board, recipient)
}

fn preview(value: &str) -> String {
    value.chars().take(280).collect()
}

fn current_time() -> u64 {
    clock_ms().unwrap_or(0)
}

pub fn now_ms() -> Result<u64> {
    clock_ms()
}

impl Store {
    pub async fn inbox_state(&self, board: &str, recipient: &InboxOwner) -> Result<InboxState> {
        let key = key_for(board, recipient)?;
        self.inbox.state::<InboxState, v1::InboxEvent>(&key).await
    }

    async fn run_inbox<C>(&self, board: &str, recipient: &InboxOwner, command: &C) -> Result<Result<(), InboxError>>
    where
        C: Decider<StreamId = str, State = InboxState, Event = v1::InboxEvent, DecideError = InboxError> + Sync,
    {
        let key = key_for(board, recipient)?;
        let store = self.inbox.store()?;
        let scoped = ScopedInboxCommand { key: &key, command };
        let result = Box::pin(
            CommandExecution::new(&store, &scoped)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(_) => Ok(Ok(())),
            Err(CommandError::Decide(error) | CommandError::Evolve(error)) => Ok(Err(error)),
            Err(error) => Err(error.into()),
        }
    }

    async fn advance_inbox_scan(&self, board: &str, recipient: &InboxOwner, cursor: &str) -> Result<()> {
        match self
            .run_inbox(
                board,
                recipient,
                &AdvanceInboxScan {
                    cursor: cursor.to_owned(),
                },
            )
            .await?
        {
            Ok(()) | Err(InboxError::NoAttention) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Catch up one recipient from the durable Board feed. Observations and
    /// the scan cursor are separate typed intents, both guarded by OCC.
    pub async fn sync_inbox(&self, board: &str, caller: &Caller) -> Result<InboxState> {
        let recipient = owner(caller);
        self.sync_triage_review_requests(board, caller).await?;
        let state = self.inbox_state(board, &recipient).await?;
        let mut after = state.cursor.map(Cursor);
        let now = current_time();
        let mut lookups = InboxSyncLookups::default();
        loop {
            let scanned = Feed::new(self)
                .scan_page(
                    board,
                    &caller.access,
                    after.as_ref(),
                    &EventFilter::default(),
                    SCAN_PAGE,
                )
                .await?;
            if scanned.is_empty() {
                break;
            }
            let mut next = after.clone();
            for record in &scanned {
                next = Some(Cursor::at(board, record.position));
                if let Some(event) = &record.visible {
                    if matches!(&event.event, FeedPayload::Board(_)) {
                        lookups.clear();
                    }
                    self.observe_feed_event(board, caller, &recipient, event, now, &mut lookups)
                        .await?;
                }
            }
            if let Some(cursor) = &next {
                self.advance_inbox_scan(board, &recipient, &cursor.0).await?;
            }
            let complete = scanned.len() < SCAN_PAGE;
            after = next;
            if complete {
                break;
            }
        }
        self.surface_due_reminders(board, caller).await?;
        self.inbox_state(board, &recipient).await
    }

    async fn observe_feed_event(
        &self,
        board: &str,
        caller: &Caller,
        recipient: &InboxOwner,
        event: &crate::feed::FeedEvent,
        now: u64,
        lookups: &mut InboxSyncLookups,
    ) -> Result<()> {
        let actor = event.actor.clone().unwrap_or_default();
        let cursor = event.cursor.0.clone();
        let (issue_id, facts, context, mention_origin, mentioned) = match &event.event {
            FeedPayload::Issue { id, facts, .. } => {
                if !lookups.can_read_issue(self, board, caller, id).await {
                    return Ok(());
                }
                let context = ReasonContext {
                    source_id: id.clone(),
                    actor: actor.clone(),
                    comment_id: None,
                    cursor: cursor.clone(),
                    preview: preview(&facts.body),
                    occurred_at_ms: now,
                };
                (
                    id.clone(),
                    Some(facts.as_ref().clone()),
                    context,
                    Some(format!("issue:{id}")),
                    {
                        let actor_id = recipient.actor.as_str();
                        !facts.silent_mentions.iter().any(|id| id == actor_id)
                            && (board_domain::thread::mentioned_handles(&facts.title).contains(actor_id)
                                || board_domain::thread::mentioned_handles(&facts.body).contains(actor_id))
                    },
                )
            }
            FeedPayload::Thread(thread) => {
                let issue_id = thread.thread_id.clone();
                if !lookups.can_read_issue(self, board, caller, &issue_id).await {
                    return Ok(());
                }
                let message = thread.message.as_option();
                let message_id = message.map(|message| message.id.clone()).unwrap_or_default();
                let text = message
                    .and_then(|message| message.content.as_option())
                    .map(|content| content.markdown.as_str())
                    .unwrap_or_default();
                let context = ReasonContext {
                    source_id: message_id.clone(),
                    actor: actor.clone(),
                    comment_id: Some(message_id.clone()),
                    cursor: cursor.clone(),
                    preview: preview(text),
                    occurred_at_ms: now,
                };
                let mention_change = matches!(
                    thread.change.as_option().and_then(|change| change.change.as_ref()),
                    Some(ThreadChangeCase::Posted(_) | ThreadChangeCase::Edited(_))
                );
                let mentioned = mention_change
                    && message
                        .and_then(|message| message.mentions.as_option())
                        .is_some_and(|mentions| mentions.values.iter().any(|id| id == &recipient.actor));
                (issue_id, None, context, mention_change.then_some(message_id), mentioned)
            }
            FeedPayload::Artifact { issue, .. } => {
                if !lookups.can_read_issue(self, board, caller, issue).await {
                    return Ok(());
                }
                (
                    issue.clone(),
                    None,
                    ReasonContext {
                        source_id: issue.clone(),
                        actor: actor.clone(),
                        comment_id: None,
                        cursor: cursor.clone(),
                        preview: String::new(),
                        occurred_at_ms: now,
                    },
                    None,
                    false,
                )
            }
            FeedPayload::IssueRelationship { thread, .. } | FeedPayload::DuplicateRelationship { thread, .. } => {
                if !lookups.can_read_issue(self, board, caller, thread).await {
                    return Ok(());
                }
                (
                    thread.clone(),
                    None,
                    ReasonContext {
                        source_id: thread.clone(),
                        actor: actor.clone(),
                        comment_id: None,
                        cursor: cursor.clone(),
                        preview: String::new(),
                        occurred_at_ms: now,
                    },
                    None,
                    false,
                )
            }
            _ => return Ok(()),
        };
        let sequence = event.cursor.position(board)?;
        let subscribed = lookups.subscribed_after(self, board, caller, &issue_id, sequence).await;
        let assignees = facts.as_ref().map(|facts| facts.assignees.iter().cloned().collect());
        let review = facts.as_ref().and_then(|facts| {
            let work = facts.work.as_ref()?;
            (work.kind == WorkKind::Review).then(|| ReviewObservation {
                source_id: work.task_id.clone(),
                revision: work.issue_revision,
                active: work.state == WorkState::Active,
                recipient_actor: work.assignee_actor.clone(),
                context: ReasonContext {
                    source_id: work.task_id.clone(),
                    actor: work.requested_by.clone(),
                    comment_id: None,
                    cursor: cursor.clone(),
                    preview: preview(&facts.title),
                    occurred_at_ms: now,
                },
            })
        });
        let command = ObserveInbox {
            owner: recipient.clone(),
            issue_id: issue_id.clone(),
            source_key: cursor,
            assignees,
            mention_origin,
            mentioned,
            subscribed,
            review: review.clone(),
            context,
        };
        match self.run_inbox(board, recipient, &command).await? {
            Ok(()) | Err(InboxError::AlreadyObserved | InboxError::NoAttention) => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(review) = review.filter(|review| !review.active) {
            match self
                .run_inbox(
                    board,
                    recipient,
                    &RetractInboxReview {
                        issue_id,
                        source_id: review.source_id,
                        revision: review.revision,
                    },
                )
                .await?
            {
                Ok(()) | Err(InboxError::Missing | InboxError::NoAttention) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    async fn surface_due_reminders(&self, board: &str, caller: &Caller) -> Result<()> {
        let recipient = owner(caller);
        let state = self.inbox_state(board, &recipient).await?;
        let now = current_time();
        for item in state.items.values() {
            let Some(reminder) = &item.reminder else {
                continue;
            };
            if self.get_issue(board, caller, &item.issue_id).await.is_err() {
                match self
                    .run_inbox(
                        board,
                        &recipient,
                        &SuppressInboxReminder {
                            issue_id: item.issue_id.clone(),
                            reminder_id: Some(reminder.id.clone()),
                        },
                    )
                    .await?
                {
                    Ok(()) | Err(InboxError::Missing | InboxError::ReminderMissing) => {}
                    Err(error) => return Err(error.into()),
                }
                continue;
            }
            if reminder.surfaced || reminder.remind_at_ms > now {
                continue;
            }
            match self
                .run_inbox(
                    board,
                    &recipient,
                    &SurfaceInboxReminder {
                        issue_id: item.issue_id.clone(),
                        reminder_id: reminder.id.clone(),
                        now_ms: now,
                    },
                )
                .await?
            {
                Ok(()) | Err(InboxError::Snoozed | InboxError::ReminderNotDue) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub async fn read_inbox(
        &self,
        board: &str,
        caller: &Caller,
        options: InboxReadOptions,
        now_ms: u64,
    ) -> Result<InboxView> {
        self.sync_triage_review_requests(board, caller).await?;
        let recipient = owner(caller);
        let state = self.inbox_state(board, &recipient).await?;
        let mut items = Vec::new();
        for item in state.items.values() {
            if let Some(view) = self.visible_inbox_item(board, caller, item, &options, now_ms).await? {
                items.push(view);
            }
        }
        let unread_count = items.iter().filter(|item| item.active_unread).count() as u64;
        items.sort_by(|left, right| {
            right
                .revision
                .cmp(&left.revision)
                .then_with(|| {
                    right
                        .reasons
                        .iter()
                        .map(|reason| reason.occurred_at_ms)
                        .max()
                        .cmp(&left.reasons.iter().map(|reason| reason.occurred_at_ms).max())
                })
                .then_with(|| left.issue_id.cmp(&right.issue_id))
        });
        if options.limit > 0 {
            items.truncate(options.limit);
        }
        Ok(InboxView { unread_count, items })
    }

    async fn visible_inbox_item(
        &self,
        board: &str,
        caller: &Caller,
        item: &InboxItem,
        options: &InboxReadOptions,
        now_ms: u64,
    ) -> Result<Option<InboxItemView>> {
        if item.dismissed && !options.include_dismissed {
            return Ok(None);
        }
        let snoozed = item.snoozed_at(now_ms);
        if snoozed && !options.include_snoozed {
            return Ok(None);
        }
        if !item.unread && !options.include_read {
            return Ok(None);
        }
        let Ok(issue) = self.get_issue(board, caller, &item.issue_id).await else {
            return Ok(None);
        };
        let thread = self.read_thread(board, caller, &item.issue_id).await.ok();
        let mut reasons = Vec::new();
        for reason in item.reasons.values() {
            let mut reason = reason.clone();
            if let Some(comment_id) = &reason.comment_id {
                let Some(message) = thread.as_ref().and_then(|thread| thread.message(comment_id)) else {
                    continue;
                };
                if message.is_deleted() {
                    continue;
                }
                if let Some(content) = message.content.as_option() {
                    reason.preview = preview(&content.markdown);
                }
            } else if reason.kind != InboxReasonKind::Reminder {
                reason.preview = preview(&issue.data.body);
            }
            reasons.push(InboxReasonView {
                kind: reason.kind.as_str().to_owned(),
                source_id: reason.source_id,
                actor: reason.actor,
                comment_id: reason.comment_id,
                cursor: reason.cursor,
                preview: reason.preview,
                occurred_at_ms: reason.occurred_at_ms,
                revision: reason.revision,
            });
        }
        reasons.sort_by_key(|reason| (reason.revision, reason.occurred_at_ms));
        if item.unread && reasons.is_empty() {
            return Ok(None);
        }
        let latest = reasons.last();
        let comment_id = latest.and_then(|reason| reason.comment_id.clone());
        let link = if let Some(comment_id) = &comment_id {
            format!(
                "/board/inspect?{}",
                url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("board", board)
                    .append_pair("channel", issue.data.channel.as_str())
                    .append_pair("thread", &item.issue_id)
                    .append_pair("message", comment_id)
                    .finish()
            )
        } else {
            format!(
                "/board?{}",
                url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("board", board)
                    .append_pair("issue", &item.issue_id)
                    .finish()
            )
        };
        let preview = latest.map(|reason| reason.preview.clone()).unwrap_or_default();
        Ok(Some(InboxItemView {
            issue_id: item.issue_id.clone(),
            issue_number: issue.number,
            title: issue.data.title.clone(),
            revision: item.revision,
            unread: item.unread,
            active_unread: item.active_unread_at(now_ms) && !reasons.is_empty(),
            dismissed: item.dismissed,
            snooze_until_ms: item.snooze_until_ms,
            preview,
            link,
            thread_id: item.issue_id.clone(),
            comment_id,
            reasons,
        }))
    }

    pub async fn acknowledge_inbox(
        &self,
        board: &str,
        caller: &Caller,
        issue_id: &str,
        through_revision: Option<u64>,
        if_revision: Option<u64>,
    ) -> Result<InboxState> {
        self.sync_triage_review_requests(board, caller).await?;
        self.get_issue(board, caller, issue_id).await?;
        let recipient = owner(caller);
        match self
            .run_inbox(
                board,
                &recipient,
                &AcknowledgeInbox {
                    issue_id: issue_id.to_owned(),
                    through_revision,
                    if_revision,
                },
            )
            .await?
        {
            Ok(()) | Err(InboxError::NoAttention) => {}
            Err(error) => return Err(error.into()),
        }
        self.inbox_state(board, &recipient).await
    }

    pub async fn dismiss_inbox(
        &self,
        board: &str,
        caller: &Caller,
        issue_id: &str,
        through_revision: Option<u64>,
        if_revision: Option<u64>,
    ) -> Result<InboxState> {
        self.sync_triage_review_requests(board, caller).await?;
        self.get_issue(board, caller, issue_id).await?;
        let recipient = owner(caller);
        match self
            .run_inbox(
                board,
                &recipient,
                &DismissInbox {
                    issue_id: issue_id.to_owned(),
                    through_revision,
                    if_revision,
                },
            )
            .await?
        {
            Ok(()) | Err(InboxError::NoAttention) => {}
            Err(error) => return Err(error.into()),
        }
        self.inbox_state(board, &recipient).await
    }

    pub async fn snooze_inbox(
        &self,
        board: &str,
        caller: &Caller,
        issue_id: &str,
        until_ms: u64,
        if_revision: Option<u64>,
    ) -> Result<InboxState> {
        self.sync_triage_review_requests(board, caller).await?;
        self.get_issue(board, caller, issue_id).await?;
        ensure!(
            until_ms == 0 || until_ms > current_time(),
            crate::InvalidRequest("snooze time is past")
        );
        let recipient = owner(caller);
        match self
            .run_inbox(
                board,
                &recipient,
                &SnoozeInbox {
                    issue_id: issue_id.to_owned(),
                    until_ms,
                    if_revision,
                },
            )
            .await?
        {
            Ok(()) | Err(InboxError::NoAttention) => {}
            Err(error) => return Err(error.into()),
        }
        self.inbox_state(board, &recipient).await
    }

    pub async fn set_inbox_reminder(
        &self,
        board: &str,
        caller: &Caller,
        issue_id: &str,
        reminder_id: &str,
        remind_at_ms: u64,
    ) -> Result<InboxState> {
        self.sync_triage_review_requests(board, caller).await?;
        self.get_issue(board, caller, issue_id).await?;
        let recipient = owner(caller);
        match self
            .run_inbox(
                board,
                &recipient,
                &ScheduleInboxReminder {
                    issue_id: issue_id.to_owned(),
                    reminder_id: reminder_id.to_owned(),
                    remind_at_ms,
                },
            )
            .await?
        {
            Ok(()) | Err(InboxError::NoAttention) => {}
            Err(error) => return Err(error.into()),
        }
        self.inbox_state(board, &recipient).await
    }

    pub async fn record_pending_review_request(&self, request: PendingReviewRequest) -> Result<()> {
        board_id(&request.board)?;
        ensure!(!request.issue_id.is_empty(), crate::InvalidRequest("review issue"));
        ensure!(!request.source_id.is_empty(), crate::InvalidRequest("review source"));
        let now = current_time();
        let context = ReasonContext {
            source_id: request.source_id.clone(),
            actor: request.requested_by.clone(),
            comment_id: None,
            cursor: String::new(),
            preview: request.preview.clone(),
            occurred_at_ms: now,
        };
        let command = ObserveInbox {
            owner: request.recipient.clone(),
            issue_id: request.issue_id.clone(),
            source_key: format!(
                "review-request:{}:{}:{}",
                request.issue_id, request.source_id, request.revision
            ),
            assignees: None,
            mention_origin: None,
            mentioned: false,
            subscribed: false,
            review: Some(ReviewObservation {
                source_id: request.source_id.clone(),
                revision: request.revision,
                active: true,
                recipient_actor: request.recipient.actor.clone(),
                context,
            }),
            context: ReasonContext {
                source_id: request.source_id,
                actor: request.requested_by,
                comment_id: None,
                cursor: String::new(),
                preview: request.preview,
                occurred_at_ms: now,
            },
        };
        match self.run_inbox(&request.board, &request.recipient, &command).await? {
            Ok(()) | Err(InboxError::AlreadyObserved | InboxError::NoAttention) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn retract_pending_review_request(
        &self,
        board: &str,
        recipient: &InboxOwner,
        issue_id: &str,
        source_id: &str,
        revision: u64,
    ) -> Result<()> {
        match self
            .run_inbox(
                board,
                recipient,
                &RetractInboxReview {
                    issue_id: issue_id.to_owned(),
                    source_id: source_id.to_owned(),
                    revision,
                },
            )
            .await?
        {
            Ok(()) | Err(InboxError::Missing | InboxError::NoAttention) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
