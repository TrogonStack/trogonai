//! Durable per-recipient attention state.
//!
//! Source observations come from the authorized Board feed. The inbox records
//! only attention facts; reads re-check issue and comment visibility, and
//! acknowledgement never mutates the source issue, triage, approval or task.

use crate::{
    Store,
    access::{AccessError, Caller, pending_permission},
    board_id,
    clock::clock_ms,
    feed::{Cursor, EventFilter, Feed, FeedPayload},
    issues::work::{WorkKind, WorkState},
    tasks::TaskQueue,
};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{Permissions, Principal},
    inbox::{
        AcknowledgeInbox, AdvanceInboxScan, DismissInbox, InboxError, InboxItem, InboxOwner, InboxReason,
        InboxReasonKind, InboxState, ObserveInbox, ObserveScannedInbox, ReasonContext, RetractInboxReview,
        ReviewObservation, ScheduleInboxReminder, SnoozeInbox, SuppressInboxReminder, SurfaceInboxReminder,
    },
    issue::{Issue, IssueError},
    task::{TaskEventCase, TaskExt, TaskStatusCase, v1::TaskPermission},
    thread::{ThreadChangeCase, ThreadError, ThreadState},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};
use trogonai_proto::board::inbox::v1;

use crate::constants::PERMISSION_REVIEW_SOURCE_PREFIX;
use crate::constants::{INBOX_SCAN_CONFLICT_RETRIES, INBOX_SCAN_PAGE};

fn inbox_thread_id(source: &str) -> Result<String> {
    if crate::valid_thread_id(source) {
        return Ok(source.to_owned());
    }
    crate::issues::discussion_id(source)
}

fn permission_source_id(thread_id: &str, permission: &TaskPermission) -> String {
    // The lease holder may reuse session and tool-call IDs. Only the
    // request ID is unique for the entire lease, including after a clear.
    format!(
        "{PERMISSION_REVIEW_SOURCE_PREFIX}v2:{thread_id}:{}:{}",
        permission.epoch,
        URL_SAFE_NO_PAD.encode(permission.request_id.as_deref().unwrap_or_default())
    )
}

fn permission_preview(permission: &TaskPermission) -> String {
    let options = permission
        .options
        .iter()
        .map(|option| option.label.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if options.is_empty() {
        "Agent permission request".to_owned()
    } else {
        format!("Agent permission request: {options}")
    }
}

fn permission_reason(reason: &InboxReason) -> bool {
    reason.kind == InboxReasonKind::ReviewRequest && reason.source_id.starts_with(PERMISSION_REVIEW_SOURCE_PREFIX)
}

#[cfg(feature = "test-support")]
impl Store {
    pub fn fail_inbox_source_reads(&mut self) {
        self.fail_inbox_source = true;
    }

    pub fn fail_inbox_permission_reads(&mut self) {
        self.fail_permission_reads = true;
    }

    pub fn fail_inbox_subscription_reads(&mut self) {
        self.fail_inbox_subscription = true;
    }

    pub fn pause_next_inbox_advance(&mut self, pause: std::sync::Arc<crate::InboxSyncPause>) {
        self.inbox_sync_pause = Some(pause);
    }
}

mod triage;

/// Per-scan lookup cache. Read paths still re-check current visibility; this
/// only avoids reloading the same issue and subscription for every feed event.
#[derive(Default)]
struct InboxSyncLookups {
    readable_issues: HashSet<String>,
    subscriptions: HashMap<String, Option<Cursor>>,
}

impl InboxSyncLookups {
    async fn can_read_issue(&mut self, store: &Store, board: &str, caller: &Caller, id: &str) -> Result<bool> {
        if self.readable_issues.contains(id) {
            return Ok(true);
        }
        let readable = store.inbox_issue(board, caller, id).await?.is_some();
        if readable {
            self.readable_issues.insert(id.to_owned());
        }
        Ok(readable)
    }

    async fn subscribed_after(
        &mut self,
        store: &Store,
        board: &str,
        caller: &Caller,
        issue_id: &str,
        sequence: u64,
    ) -> Result<bool> {
        let floor = if let Some(floor) = self.subscriptions.get(issue_id) {
            floor.clone()
        } else {
            let floor = store.inbox_subscription(board, caller, issue_id).await?;
            self.subscriptions.insert(issue_id.to_owned(), floor.clone());
            floor
        };
        Ok(floor
            .map(|floor| floor.position(board))
            .transpose()?
            .is_some_and(|floor| sequence > floor))
    }

    fn clear(&mut self) {
        self.readable_issues.clear();
        self.subscriptions.clear();
    }
}

async fn readable_thread(store: &Store, board: &str, caller: &Caller, id: &str) -> Result<bool> {
    match store.read_thread(board, caller, id).await {
        Ok(_) => Ok(true),
        Err(error) if authoritatively_unavailable(&error) => Ok(false),
        Err(error) => Err(error),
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

fn authoritatively_unavailable(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(cause.downcast_ref::<IssueError>(), Some(IssueError::Missing))
            || matches!(cause.downcast_ref::<AccessError>(), Some(AccessError::Denied))
            || matches!(
                cause.downcast_ref::<ThreadError>(),
                Some(ThreadError::Deleted | ThreadError::NoThread)
            )
            || matches!(
                cause.downcast_ref::<crate::ResolveError>(),
                Some(crate::ResolveError::Deleted | crate::ResolveError::Displaced)
            )
    })
}

fn reason_position(board: &str, reason: &InboxReasonView) -> Option<u64> {
    (!reason.cursor.is_empty())
        .then(|| Cursor(reason.cursor.clone()).position(board).ok())
        .flatten()
}

fn compare_reason_recency(board: &str, left: &InboxReasonView, right: &InboxReasonView) -> std::cmp::Ordering {
    left.occurred_at_ms
        .cmp(&right.occurred_at_ms)
        .then_with(|| reason_position(board, left).cmp(&reason_position(board, right)))
        .then_with(|| left.revision.cmp(&right.revision))
        .then_with(|| left.kind.cmp(&right.kind))
        .then_with(|| left.source_id.cmp(&right.source_id))
        .then_with(|| left.comment_id.cmp(&right.comment_id))
        .then_with(|| left.actor.cmp(&right.actor))
}

fn compare_item_recency(board: &str, left: &InboxItemView, right: &InboxItemView) -> std::cmp::Ordering {
    match (left.reasons.last(), right.reasons.last()) {
        (Some(left_reason), Some(right_reason)) => compare_reason_recency(board, right_reason, left_reason)
            .then_with(|| right.revision.cmp(&left.revision))
            .then_with(|| left.issue_id.cmp(&right.issue_id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => left.issue_id.cmp(&right.issue_id),
    }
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

    async fn inbox_issue(&self, board: &str, caller: &Caller, id: &str) -> Result<Option<Issue>> {
        let result = self.get_issue(board, caller, id).await;
        #[cfg(feature = "test-support")]
        let result = if self.fail_inbox_source {
            Err(anyhow::anyhow!("simulated inbox source read failure"))
        } else {
            result
        };
        match result {
            Ok(issue) => Ok(Some(issue)),
            Err(error) => {
                if !authoritatively_unavailable(&error) {
                    return Err(error);
                }
                Ok(None)
            }
        }
    }

    async fn inbox_subscription(&self, board: &str, caller: &Caller, issue_id: &str) -> Result<Option<Cursor>> {
        #[cfg(feature = "test-support")]
        if self.fail_inbox_subscription {
            anyhow::bail!("simulated inbox subscription read failure");
        }
        self.subscription_floor(board, caller, &inbox_thread_id(issue_id)?)
            .await
    }

    async fn advance_inbox_scan(
        &self,
        board: &str,
        recipient: &InboxOwner,
        expected_cursor: Option<&str>,
        cursor: &str,
    ) -> Result<Result<(), InboxError>> {
        self.run_inbox(
            board,
            recipient,
            &AdvanceInboxScan {
                expected_cursor: expected_cursor.map(str::to_owned),
                cursor: cursor.to_owned(),
            },
        )
        .await
    }

    /// Catch up one recipient from the durable Board feed. Observations and
    /// the scan cursor are separate typed intents, both guarded by OCC.
    pub async fn sync_inbox(&self, board: &str, caller: &Caller) -> Result<InboxState> {
        let recipient = owner(caller);
        self.sync_triage_review_requests(board, caller).await?;
        let mut conflicts = 0;
        loop {
            let state = self.inbox_state(board, &recipient).await?;
            let mut after = state.cursor.map(Cursor);
            let mut lookups = InboxSyncLookups::default();
            let mut stale = false;
            loop {
                let scanned = Feed::new(self)
                    .scan_page(
                        board,
                        &caller.access,
                        after.as_ref(),
                        &EventFilter::default(),
                        INBOX_SCAN_PAGE,
                    )
                    .await?;
                if scanned.is_empty() {
                    break;
                }
                let expected_cursor = after.as_ref().map(|cursor| cursor.0.clone());
                let mut next = after.clone();
                for record in &scanned {
                    next = Some(Cursor::at(board, record.position));
                    if !self
                        .observe_feed_event(
                            board,
                            caller,
                            &recipient,
                            expected_cursor.as_deref(),
                            record,
                            &mut lookups,
                        )
                        .await?
                    {
                        stale = true;
                        break;
                    }
                }
                if stale {
                    break;
                }
                #[cfg(feature = "test-support")]
                if let Some(pause) = &self.inbox_sync_pause {
                    pause.wait().await;
                }
                if let Some(cursor) = &next {
                    match self
                        .advance_inbox_scan(board, &recipient, expected_cursor.as_deref(), &cursor.0)
                        .await?
                    {
                        Ok(()) | Err(InboxError::NoAttention) => {}
                        Err(InboxError::ScanConflict) => {
                            stale = true;
                            break;
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
                let complete = scanned.len() < INBOX_SCAN_PAGE;
                after = next;
                if complete {
                    break;
                }
            }
            if stale {
                conflicts += 1;
                ensure!(
                    conflicts < INBOX_SCAN_CONFLICT_RETRIES,
                    "inbox scan conflicted repeatedly"
                );
                continue;
            }
            self.surface_due_reminders(board, caller).await?;
            let state = self.inbox_state(board, &recipient).await?;
            let retracted = self.retract_stale_permissions(board, &recipient, &state).await?;
            let restored = Box::pin(self.discover_pending_permissions(board, caller, &recipient, &state)).await?;
            if retracted || restored {
                return self.inbox_state(board, &recipient).await;
            }
            return Ok(state);
        }
    }

    async fn observe_feed_event(
        &self,
        board: &str,
        caller: &Caller,
        recipient: &InboxOwner,
        expected_cursor: Option<&str>,
        record: &crate::feed::ScannedEvent,
        lookups: &mut InboxSyncLookups,
    ) -> Result<bool> {
        let Some(event) = &record.visible else {
            return Ok(true);
        };
        if matches!(&event.event, FeedPayload::Board(_)) {
            lookups.clear();
            return Ok(true);
        }
        let actor = event.actor.clone().unwrap_or_default();
        let cursor = event.cursor.0.clone();
        let observed_time = u64::try_from(record.recorded_at.timestamp_millis()).unwrap_or_default();
        let (issue_id, facts, context, mention_origin, mentioned) = match &event.event {
            FeedPayload::Issue { id, facts, .. } => {
                if !lookups.can_read_issue(self, board, caller, id).await? {
                    return Ok(true);
                }
                let context = ReasonContext {
                    source_id: id.clone(),
                    actor: actor.clone(),
                    comment_id: None,
                    cursor: cursor.clone(),
                    preview: preview(&facts.body),
                    occurred_at_ms: observed_time,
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
                let candidate = crate::issues::issue_for_thread(&thread.thread_id)?;
                let issue_id = if lookups.can_read_issue(self, board, caller, &candidate).await? {
                    candidate
                } else if readable_thread(self, board, caller, &thread.thread_id).await? {
                    thread.thread_id.clone()
                } else {
                    return Ok(true);
                };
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
                    occurred_at_ms: observed_time,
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
                if !lookups.can_read_issue(self, board, caller, issue).await? {
                    return Ok(true);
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
                        occurred_at_ms: observed_time,
                    },
                    None,
                    false,
                )
            }
            FeedPayload::IssueRelationship { thread, .. } | FeedPayload::DuplicateRelationship { thread, .. } => {
                let issue_id = crate::issues::issue_for_thread(thread)?;
                if !lookups.can_read_issue(self, board, caller, &issue_id).await? {
                    return Ok(true);
                }
                (
                    issue_id,
                    None,
                    ReasonContext {
                        source_id: thread.clone(),
                        actor: actor.clone(),
                        comment_id: None,
                        cursor: cursor.clone(),
                        preview: String::new(),
                        occurred_at_ms: observed_time,
                    },
                    None,
                    false,
                )
            }
            _ => return Ok(true),
        };
        let sequence = event.cursor.position(board)?;
        let subscribed = lookups
            .subscribed_after(self, board, caller, &issue_id, sequence)
            .await?;
        let assignees = facts.as_ref().map(|facts| facts.assignees.iter().cloned().collect());
        let mut review = facts.as_ref().and_then(|facts| {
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
                    occurred_at_ms: observed_time,
                },
            })
        });
        if let FeedPayload::Thread(thread) = &event.event
            && let Some(TaskEventCase::PermissionRequested(request)) = thread
                .change()
                .and_then(|change| change.task_event())
                .and_then(|event| event.case())
            && let Some(permission) = request.permission.as_option()
        {
            let source_id = permission_source_id(&thread.thread_id, permission);
            if self
                .current_permission_source(board, caller, &thread.thread_id)
                .await?
                .as_ref()
                == Some(&source_id)
            {
                review = Some(ReviewObservation {
                    source_id: source_id.clone(),
                    // Discovery after an access change must use the same revision
                    // as feed delivery, even when a newer lease renewal was seen.
                    revision: permission.epoch,
                    active: true,
                    recipient_actor: recipient.actor.clone(),
                    context: ReasonContext {
                        source_id,
                        actor,
                        comment_id: None,
                        cursor: cursor.clone(),
                        preview: permission_preview(permission),
                        occurred_at_ms: observed_time,
                    },
                });
            }
        }
        let command = ObserveScannedInbox {
            expected_cursor: expected_cursor.map(str::to_owned),
            observation: ObserveInbox {
                owner: recipient.clone(),
                issue_id: issue_id.clone(),
                source_key: cursor,
                assignees,
                mention_origin,
                mentioned,
                subscribed,
                review: review.clone(),
                context,
            },
        };
        match self.run_inbox(board, recipient, &command).await? {
            Ok(()) | Err(InboxError::AlreadyObserved | InboxError::NoAttention) => {}
            Err(InboxError::ScanConflict) => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        if let Some(review) = review.filter(|review| !review.active) {
            match self
                .run_inbox(
                    board,
                    recipient,
                    &RetractInboxReview {
                        issue_id: issue_id.clone(),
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
        Ok(true)
    }

    async fn answerable_permission_source(
        &self,
        board: &str,
        caller: &Caller,
        thread: &ThreadState,
        permissions: &Permissions,
    ) -> Result<Option<String>> {
        let Some((task, root)) = thread.task().zip(thread.root()) else {
            return Ok(None);
        };
        let Some(permission) = task.permission() else {
            return Ok(None);
        };
        if task.session() != Some(permission.session.as_str())
            || !self
                .native_task_access(board, caller, thread, permissions)
                .await?
                .is_some_and(|access| access.can_answer_permission)
        {
            return Ok(None);
        }
        Ok(Some(permission_source_id(&root.id, permission)))
    }

    async fn current_permission_source(&self, board: &str, caller: &Caller, issue: &str) -> Result<Option<String>> {
        match self.read_thread_with_permissions(board, caller, issue).await {
            Ok((thread, permissions)) => {
                self.answerable_permission_source(board, caller, &thread, &permissions)
                    .await
            }
            Err(error) if authoritatively_unavailable(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn inbox_permission_candidates(&self, board: &str) -> Result<Vec<String>> {
        TaskQueue::open(self).await?.permission_candidates(board).await
    }

    // Access can change after the scan cursor passed the request. Recover
    // only previously unseen calls. Acknowledgement and dismissal both keep
    // their review revision, so later renewals cannot wake the item again.
    async fn discover_pending_permissions(
        &self,
        board: &str,
        caller: &Caller,
        recipient: &InboxOwner,
        state: &InboxState,
    ) -> Result<bool> {
        if !self.supervision_writes || matches!(caller.access.principal, Principal::Workload(_)) {
            return Ok(false);
        }
        let candidates = match self.inbox_permission_candidates(board).await {
            Ok(candidates) => candidates,
            Err(error) => {
                tracing::warn!(board, %error, "Inbox permission discovery will retry on the next sync");
                return Ok(false);
            }
        };
        let mut changed = false;
        for id in candidates {
            let (thread, permissions) = match self.read_thread_with_permissions(board, caller, &id).await {
                Ok(result) => result,
                Err(error) if authoritatively_unavailable(&error) => continue,
                Err(error) => {
                    tracing::warn!(board, thread = id, %error, "Inbox permission discovery deferred");
                    continue;
                }
            };
            let Some(task) = thread.task() else { continue };
            let Some(permission) = task.permission() else { continue };
            let source_id = permission_source_id(&id, permission);
            let source = if self.is_issue_conversation(board, &id).await? {
                crate::issues::issue_for_thread(&id)?
            } else {
                id
            };
            if state
                .items
                .get(&source)
                .is_some_and(|item| item.review_revisions.contains_key(&source_id))
                || self
                    .answerable_permission_source(board, caller, &thread, &permissions)
                    .await?
                    .is_none()
            {
                continue;
            }
            let Some(TaskStatusCase::Claimed(claimed)) = task.status().case() else {
                continue;
            };
            let Some(lease) = claimed.lease.as_option() else {
                continue;
            };
            self.record_pending_review_request(PendingReviewRequest {
                board: board.to_owned(),
                issue_id: source,
                recipient: recipient.clone(),
                source_id,
                revision: permission.epoch,
                requested_by: lease.holder.clone(),
                preview: permission_preview(permission),
            })
            .await?;
            changed = true;
        }
        Ok(changed)
    }

    async fn inbox_permission_thread(&self, board: &str, thread: &str) -> Result<ThreadState> {
        #[cfg(feature = "test-support")]
        if self.fail_permission_reads {
            anyhow::bail!("simulated permission thread read failure");
        }
        self.thread_state(board, thread).await
    }

    // Capture candidates before reading current tasks. A concurrent scan can add a
    // new request in the meantime, and only the observed review revision may retire.
    async fn retract_stale_permissions(&self, board: &str, recipient: &InboxOwner, state: &InboxState) -> Result<bool> {
        let mut changed = false;
        for item in state.items.values() {
            if !item.reasons.values().any(permission_reason) {
                continue;
            }
            // The recipient stream is shared by credentials with different
            // capabilities. Only the task itself can retire its request.
            let thread_id = inbox_thread_id(&item.issue_id)?;
            let thread = match self.inbox_permission_thread(board, &thread_id).await {
                Ok(thread) => thread,
                Err(error) => {
                    tracing::warn!(board, thread = item.issue_id, %error, "Inbox permission retraction deferred");
                    continue;
                }
            };
            let now = clock_ms()?;
            let current = thread
                .root()
                .filter(|root| !root.is_deleted())
                .and_then(|_| thread.task())
                .and_then(|task| pending_permission(task, now))
                .map(|permission| permission_source_id(&thread_id, permission));
            for reason in item.reasons.values().filter(|reason| permission_reason(reason)) {
                if current.as_ref() != Some(&reason.source_id)
                    && let Some(&revision) = item.review_revisions.get(&reason.source_id)
                {
                    self.retract_pending_review_request(board, recipient, &item.issue_id, &reason.source_id, revision)
                        .await?;
                    changed = true;
                }
            }
        }
        Ok(changed)
    }

    async fn surface_due_reminders(&self, board: &str, caller: &Caller) -> Result<()> {
        let recipient = owner(caller);
        let state = self.inbox_state(board, &recipient).await?;
        let now = current_time();
        for item in state.items.values() {
            let Some(reminder) = &item.reminder else {
                continue;
            };
            let issue = self.inbox_issue(board, caller, &item.issue_id).await?;
            if issue.is_none()
                && match self.read_thread(board, caller, &inbox_thread_id(&item.issue_id)?).await {
                    Ok(_) => false,
                    Err(error) if authoritatively_unavailable(&error) => true,
                    Err(error) => return Err(error),
                }
            {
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
                Ok(())
                | Err(
                    InboxError::Snoozed
                    | InboxError::ReminderNotDue
                    | InboxError::ReminderMissing
                    | InboxError::Missing,
                ) => {}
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
        items.sort_by(|left, right| compare_item_recency(board, left, right));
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
        let thread_id = inbox_thread_id(&item.issue_id)?;
        let (thread, permissions) = match self.read_thread_with_permissions(board, caller, &thread_id).await {
            Ok(result) => result,
            Err(error) if authoritatively_unavailable(&error) => return Ok(None),
            Err(error) if item.reasons.values().any(permission_reason) => {
                tracing::warn!(board, thread = item.issue_id, %error, "Skipping unavailable permission thread");
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let issue = self.inbox_issue(board, caller, &item.issue_id).await?;
        let (title, body, channel, number) = if let Some(issue) = issue {
            (
                issue.data.title,
                issue.data.body,
                issue.data.channel.as_str().to_owned(),
                issue.number,
            )
        } else {
            let Some(root) = thread.root() else {
                return Ok(None);
            };
            let body = root
                .content
                .as_option()
                .map(|content| content.markdown.clone())
                .unwrap_or_default();
            (
                body.lines().next().unwrap_or("Task permission request").to_owned(),
                body,
                thread.channel.clone().unwrap_or_default(),
                0,
            )
        };
        let current = if item.reasons.values().any(permission_reason) {
            self.answerable_permission_source(board, caller, &thread, &permissions)
                .await?
        } else {
            None
        };
        let mut reasons = Vec::new();
        for reason in item.reasons.values() {
            if permission_reason(reason) && current.as_ref() != Some(&reason.source_id) {
                continue;
            }
            let mut reason = reason.clone();
            if let Some(comment_id) = &reason.comment_id {
                let Some(message) = thread.message(comment_id) else {
                    continue;
                };
                if message.is_deleted() {
                    continue;
                }
                if let Some(content) = message.content.as_option() {
                    reason.preview = preview(&content.markdown);
                }
            } else if reason.kind != InboxReasonKind::Reminder && !permission_reason(&reason) {
                reason.preview = preview(&body);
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
        reasons.sort_by(|left, right| compare_reason_recency(board, left, right));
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
                    .append_pair("channel", &channel)
                    .append_pair("thread", &thread_id)
                    .append_pair("message", comment_id)
                    .finish()
            )
        } else {
            let path = if number == 0 { "/board/inspect" } else { "/board" };
            format!(
                "{path}?{}",
                url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("board", board)
                    .append_pair(
                        if number == 0 { "view" } else { "issue" },
                        if number == 0 { "tasks" } else { &item.issue_id }
                    )
                    .append_pair("thread", &thread_id)
                    .finish()
            )
        };
        let preview = latest.map(|reason| reason.preview.clone()).unwrap_or_default();
        Ok(Some(InboxItemView {
            issue_id: item.issue_id.clone(),
            issue_number: number,
            title,
            revision: item.revision,
            unread: item.unread,
            active_unread: item.active_unread_at(now_ms) && !reasons.is_empty(),
            dismissed: item.dismissed,
            snooze_until_ms: item.snooze_until_ms,
            preview,
            link,
            thread_id,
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
        self.ensure_inbox_source(board, caller, issue_id).await?;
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
        self.ensure_inbox_source(board, caller, issue_id).await?;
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
        self.ensure_inbox_source(board, caller, issue_id).await?;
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
        self.ensure_inbox_source(board, caller, issue_id).await?;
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

    async fn ensure_inbox_source(&self, board: &str, caller: &Caller, id: &str) -> Result<()> {
        if self.inbox_issue(board, caller, id).await?.is_some() {
            return Ok(());
        }
        self.read_thread(board, caller, id).await.map(|_| ())
    }

    pub async fn record_pending_review_request(&self, request: PendingReviewRequest) -> Result<()> {
        board_id(&request.board)?;
        ensure!(
            board_domain::board::valid_issue_id(&request.issue_id) || crate::valid_thread_id(&request.issue_id),
            crate::InvalidRequest("review issue")
        );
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
