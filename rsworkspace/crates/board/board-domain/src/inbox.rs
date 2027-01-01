//! Durable personal attention state for one human or agent identity.
//!
//! Observation, acknowledgement, dismissal, snooze and reminders are separate
//! typed intents. None of them changes issue, triage, approval or task state.

use crate::board::Principal;
use std::collections::{BTreeMap, BTreeSet};
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogonai_board_coordination_proto::inbox::{InboxEventCase, v1};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InboxReasonKind {
    Mention,
    Assignment,
    ReviewRequest,
    Subscription,
    Reminder,
}

impl InboxReasonKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mention => "mention",
            Self::Assignment => "assignment",
            Self::ReviewRequest => "review_request",
            Self::Subscription => "subscription",
            Self::Reminder => "reminder",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "mention" => Some(Self::Mention),
            "assignment" => Some(Self::Assignment),
            "review_request" => Some(Self::ReviewRequest),
            "subscription" => Some(Self::Subscription),
            "reminder" => Some(Self::Reminder),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxOwner {
    pub principal: Principal,
    pub profile: Option<String>,
    pub actor: String,
}

impl InboxOwner {
    pub fn principal_id(&self) -> &str {
        match &self.principal {
            Principal::Person(id) | Principal::Workload(id) => id.as_str(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxReason {
    pub kind: InboxReasonKind,
    pub key: String,
    pub source_id: String,
    pub actor: String,
    pub comment_id: Option<String>,
    pub cursor: String,
    pub preview: String,
    pub occurred_at_ms: u64,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxReminder {
    pub id: String,
    pub remind_at_ms: u64,
    pub surfaced: bool,
}

impl InboxReminder {
    fn is_pending(&self, id: &str) -> bool {
        self.id == id && !self.surfaced
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboxItem {
    pub issue_id: String,
    pub revision: u64,
    pub unread: bool,
    pub reasons: BTreeMap<String, InboxReason>,
    pub seen_sources: BTreeSet<String>,
    pub assignees: BTreeSet<String>,
    pub mention_observed: BTreeMap<String, bool>,
    pub review_revisions: BTreeMap<String, u64>,
    pub dismissed: bool,
    pub snooze_until_ms: Option<u64>,
    pub reminder: Option<InboxReminder>,
}

impl InboxItem {
    pub fn snoozed_at(&self, now_ms: u64) -> bool {
        self.snooze_until_ms.is_some_and(|until| until > now_ms)
    }

    pub fn active_unread_at(&self, now_ms: u64) -> bool {
        self.unread && !self.dismissed && !self.snoozed_at(now_ms)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboxState {
    cursor: Option<String>,
    items: BTreeMap<String, InboxItem>,
}

impl InboxState {
    pub fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }

    pub fn into_cursor(self) -> Option<String> {
        self.cursor
    }

    pub fn items(&self) -> &BTreeMap<String, InboxItem> {
        &self.items
    }

    pub fn into_items(self) -> BTreeMap<String, InboxItem> {
        self.items
    }

    pub fn unread_count_at(&self, now_ms: u64) -> u64 {
        self.items.values().filter(|item| item.active_unread_at(now_ms)).count() as u64
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReasonContext {
    pub source_id: String,
    pub actor: String,
    pub comment_id: Option<String>,
    pub cursor: String,
    pub preview: String,
    pub occurred_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewObservation {
    pub source_id: String,
    pub revision: u64,
    pub active: bool,
    pub recipient_actor: String,
    pub context: ReasonContext,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxObservation {
    pub owner: InboxOwner,
    pub issue_id: String,
    pub source_key: String,
    pub assignees: Option<BTreeSet<String>>,
    pub mention_origin: Option<String>,
    pub mentioned: bool,
    pub subscribed: bool,
    pub review: Option<ReviewObservation>,
    pub context: ReasonContext,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserveInbox(InboxObservation);

impl TryFrom<InboxObservation> for ObserveInbox {
    type Error = InboxError;

    fn try_from(observation: InboxObservation) -> Result<Self, Self::Error> {
        validate_observation(&observation.issue_id, &observation.source_key)?;
        Ok(Self(observation))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserveScannedInbox<'a> {
    pub expected_cursor: Option<&'a str>,
    pub observation: ObserveInbox,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcknowledgeInbox {
    pub issue_id: String,
    pub through_revision: Option<u64>,
    pub if_revision: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DismissInbox {
    pub issue_id: String,
    pub through_revision: Option<u64>,
    pub if_revision: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnoozeInbox {
    pub issue_id: String,
    pub until_ms: u64,
    pub if_revision: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleInboxReminder<'a> {
    issue_id: &'a str,
    reminder_id: &'a str,
    remind_at_ms: u64,
}

impl<'a> ScheduleInboxReminder<'a> {
    pub fn new(issue_id: &'a str, reminder_id: &'a str, remind_at_ms: u64) -> Result<Self, InboxError> {
        validate_reminder(reminder_id, remind_at_ms)?;
        Ok(Self {
            issue_id,
            reminder_id,
            remind_at_ms,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceInboxReminder {
    pub issue_id: String,
    pub reminder_id: String,
    pub now_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuppressInboxReminder {
    pub issue_id: String,
    pub reminder_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetractInboxReview {
    pub issue_id: String,
    pub source_id: String,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvanceInboxScan<'a> {
    expected_cursor: Option<&'a str>,
    cursor: &'a str,
}

impl<'a> AdvanceInboxScan<'a> {
    pub fn new(expected_cursor: Option<&'a str>, cursor: &'a str) -> Result<Self, InboxError> {
        validate_scan_cursor(cursor)?;
        Ok(Self {
            expected_cursor,
            cursor,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InboxError {
    #[error("inbox source was already observed")]
    AlreadyObserved,
    #[error("inbox item is missing")]
    Missing,
    #[error("inbox observation has no attention")]
    NoAttention,
    #[error("inbox item has no pending reminder")]
    ReminderMissing,
    #[error("inbox reminder is not due")]
    ReminderNotDue,
    #[error("inbox item is snoozed")]
    Snoozed,
    #[error("inbox item revision changed")]
    RevisionConflict,
    #[error("inbox scan changed")]
    ScanConflict,
    #[error("invalid {0}")]
    Invalid(&'static str),
}

fn validate_observation(issue_id: &str, source_key: &str) -> Result<(), InboxError> {
    if issue_id.is_empty() || source_key.is_empty() {
        return Err(InboxError::Invalid("inbox observation"));
    }
    Ok(())
}

fn validate_scan_cursor(cursor: &str) -> Result<(), InboxError> {
    if cursor.is_empty() {
        return Err(InboxError::Invalid("inbox scan cursor"));
    }
    Ok(())
}

fn validate_reminder(id: &str, remind_at_ms: u64) -> Result<(), InboxError> {
    if id.trim().is_empty() || remind_at_ms == 0 {
        return Err(InboxError::Invalid("inbox reminder"));
    }
    Ok(())
}

fn reason_from_proto(value: &v1::InboxReason) -> Result<InboxReason, InboxError> {
    Ok(InboxReason {
        kind: InboxReasonKind::parse(&value.kind).ok_or(InboxError::Invalid("inbox reason"))?,
        key: value.key.clone(),
        source_id: value.source_id.clone(),
        actor: value.actor.clone(),
        comment_id: (!value.comment_id.is_empty()).then(|| value.comment_id.clone()),
        cursor: value.cursor.clone(),
        preview: value.preview.clone(),
        occurred_at_ms: value.occurred_at_ms,
        revision: value.revision,
    })
}

fn reason_proto(value: &InboxReason) -> v1::InboxReason {
    v1::InboxReason {
        kind: value.kind.as_str().to_owned(),
        key: value.key.clone(),
        source_id: value.source_id.clone(),
        actor: value.actor.clone(),
        comment_id: value.comment_id.clone().unwrap_or_default(),
        cursor: value.cursor.clone(),
        preview: value.preview.clone(),
        occurred_at_ms: value.occurred_at_ms,
        revision: value.revision,
    }
}

fn event(event: InboxEventCase) -> v1::InboxEvent {
    v1::InboxEvent { event: Some(event) }
}

impl Evolve<v1::InboxEvent> for InboxState {
    type Error = InboxError;

    fn evolve(self, event: &v1::InboxEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.event.as_ref().ok_or(InboxError::Invalid("inbox event"))? {
            InboxEventCase::AttentionObserved(observed) => {
                validate_observation(&observed.issue_id, &observed.source_key)?;
                let item = state
                    .items
                    .entry(observed.issue_id.clone())
                    .or_insert_with(|| InboxItem {
                        issue_id: observed.issue_id.clone(),
                        ..Default::default()
                    });
                item.seen_sources.insert(observed.source_key.clone());
                if observed.assignees_known {
                    item.assignees = observed.assignees.iter().cloned().collect();
                }
                if !observed.mention_origin.is_empty() {
                    item.mention_observed
                        .insert(observed.mention_origin.clone(), observed.mentioned);
                }
                if !observed.review_source_id.is_empty() {
                    if observed.review_active {
                        let current = item
                            .review_revisions
                            .entry(observed.review_source_id.clone())
                            .or_insert(0);
                        *current = (*current).max(observed.review_revision);
                    } else if item
                        .review_revisions
                        .get(&observed.review_source_id)
                        .is_some_and(|revision| *revision <= observed.review_revision)
                    {
                        item.review_revisions.remove(&observed.review_source_id);
                    }
                }
                if observed.revision > 0 {
                    item.revision = observed.revision;
                }
                if !observed.reasons.is_empty() {
                    if item.dismissed {
                        item.reasons.clear();
                        item.dismissed = false;
                    }
                    item.unread = true;
                    if observed.wake {
                        item.snooze_until_ms = None;
                    }
                    for value in &observed.reasons {
                        let reason = reason_from_proto(value)?;
                        item.reasons.insert(reason.key.clone(), reason);
                    }
                }
            }
            InboxEventCase::ScanAdvanced(scan) => {
                validate_scan_cursor(&scan.cursor)?;
                state.cursor = Some(scan.cursor.clone());
            }
            InboxEventCase::Read(read) => {
                if let Some(item) = state.items.get_mut(&read.issue_id) {
                    item.reasons.retain(|_, reason| reason.revision > read.through_revision);
                    item.unread = !item.reasons.is_empty();
                }
            }
            InboxEventCase::Dismissed(dismissed) => {
                if let Some(item) = state.items.get_mut(&dismissed.issue_id) {
                    if dismissed.through_revision >= item.revision {
                        item.reasons.clear();
                        item.unread = false;
                        item.dismissed = true;
                        item.snooze_until_ms = None;
                    } else {
                        item.reasons
                            .retain(|_, reason| reason.revision > dismissed.through_revision);
                        item.unread = !item.reasons.is_empty();
                        item.dismissed = false;
                    }
                }
            }
            InboxEventCase::Snoozed(snoozed) => {
                if let Some(item) = state.items.get_mut(&snoozed.issue_id) {
                    item.snooze_until_ms = (snoozed.until_ms > 0).then_some(snoozed.until_ms);
                }
            }
            InboxEventCase::ReminderScheduled(scheduled) => {
                validate_reminder(&scheduled.reminder_id, scheduled.remind_at_ms)?;
                let item = state
                    .items
                    .entry(scheduled.issue_id.clone())
                    .or_insert_with(|| InboxItem {
                        issue_id: scheduled.issue_id.clone(),
                        ..Default::default()
                    });
                item.reminder = Some(InboxReminder {
                    id: scheduled.reminder_id.clone(),
                    remind_at_ms: scheduled.remind_at_ms,
                    surfaced: false,
                });
            }
            InboxEventCase::ReminderSurfaced(surfaced) => {
                let reason =
                    reason_from_proto(surfaced.reason.as_option().ok_or(InboxError::Invalid("inbox reason"))?)?;
                let item = state.items.get_mut(&surfaced.issue_id).ok_or(InboxError::Missing)?;
                let reminder = item
                    .reminder
                    .as_mut()
                    .filter(|reminder| reminder.is_pending(&surfaced.reminder_id))
                    .ok_or(InboxError::ReminderMissing)?;
                reminder.surfaced = true;
                item.revision = surfaced.revision;
                item.unread = true;
                item.dismissed = false;
                item.snooze_until_ms = None;
                item.reasons.insert(reason.key.clone(), reason);
            }
            InboxEventCase::ReminderSuppressed(suppressed) => {
                if let Some(item) = state.items.get_mut(&suppressed.issue_id)
                    && item
                        .reminder
                        .as_ref()
                        .is_none_or(|reminder| reminder.id == suppressed.reminder_id)
                {
                    item.reminder = None;
                }
            }
            InboxEventCase::ReviewRetracted(retracted) => {
                if let Some(item) = state.items.get_mut(&retracted.issue_id) {
                    if item
                        .review_revisions
                        .get(&retracted.source_id)
                        .is_some_and(|rev| *rev > retracted.revision)
                    {
                        return Ok(state);
                    }
                    // Keep the retracted revision as a floor. A delayed
                    // observation from an older snapshot must not resurrect a
                    // request that was already retracted.
                    item.review_revisions
                        .insert(retracted.source_id.clone(), retracted.revision);
                    item.reasons.retain(|_, reason| {
                        reason.kind != InboxReasonKind::ReviewRequest || reason.source_id != retracted.source_id
                    });
                    item.unread = !item.reasons.is_empty();
                }
            }
        }
        Ok(state)
    }
}

impl Terminal for InboxState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

fn observed_reason(context: &ReasonContext, kind: InboxReasonKind, revision: u64) -> InboxReason {
    let key = match kind {
        InboxReasonKind::ReviewRequest => format!("review:{}", context.source_id),
        InboxReasonKind::Reminder => format!("reminder:{}", context.source_id),
        _ => kind.as_str().to_owned(),
    };
    InboxReason {
        kind,
        key,
        source_id: context.source_id.clone(),
        actor: context.actor.clone(),
        comment_id: context.comment_id.clone(),
        cursor: context.cursor.clone(),
        preview: context.preview.clone(),
        occurred_at_ms: context.occurred_at_ms,
        revision,
    }
}

impl Decider for ObserveInbox {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.0.issue_id
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let command = &command.0;
        let item = state.items.get(&command.issue_id);
        if item.is_some_and(|item| item.seen_sources.contains(&command.source_key)) {
            return Err(InboxError::AlreadyObserved);
        }
        let previous_assignees = item.map(|item| &item.assignees);
        let previous_mention = command
            .mention_origin
            .as_ref()
            .and_then(|origin| item?.mention_observed.get(origin))
            .copied()
            .unwrap_or(false);
        let self_action = command.context.actor == command.owner.actor;
        let mut reasons = Vec::new();
        let mut wake = false;
        if !self_action {
            if command.mentioned && !previous_mention {
                reasons.push(observed_reason(&command.context, InboxReasonKind::Mention, 0));
                wake = true;
            }
            if command.subscribed {
                reasons.push(observed_reason(&command.context, InboxReasonKind::Subscription, 0));
            }
            if let Some(assignees) = &command.assignees {
                let recipient = command.owner.principal_id();
                if assignees.contains(recipient)
                    && !previous_assignees.is_some_and(|previous| previous.contains(recipient))
                {
                    reasons.push(observed_reason(&command.context, InboxReasonKind::Assignment, 0));
                }
            }
        }
        if let Some(review) = &command.review
            && review.active
            && review.recipient_actor == command.owner.actor
            && item
                .and_then(|item| item.review_revisions.get(&review.source_id))
                .is_none_or(|revision| review.revision > *revision)
        {
            reasons.push(observed_reason(&review.context, InboxReasonKind::ReviewRequest, 0));
        }
        let assignees_changed =
            command.assignees.is_some() && item.is_some_and(|item| Some(&item.assignees) != command.assignees.as_ref());
        let mention_changed = command.mention_origin.as_ref().is_some_and(|origin| {
            item.and_then(|item| item.mention_observed.get(origin)).copied() != Some(command.mentioned)
        });
        if reasons.is_empty() && (item.is_none() || !(assignees_changed || mention_changed)) {
            return Err(InboxError::NoAttention);
        }
        let revision = if reasons.is_empty() {
            0
        } else {
            item.map_or(0, |item| item.revision).saturating_add(1)
        };
        let reasons = reasons
            .into_iter()
            .map(|mut reason| {
                reason.revision = revision;
                reason
            })
            .collect();
        let review = command
            .review
            .as_ref()
            .filter(|review| review.recipient_actor == command.owner.actor)
            .map_or(("", 0, false), |review| {
                (review.source_id.as_str(), review.revision, review.active)
            });
        Ok(Decision::event(attention_event(
            command, revision, reasons, wake, review,
        )))
    }
}

#[allow(clippy::disallowed_methods)]
impl Decider for ObserveScannedInbox<'_> {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.observation.stream_id()
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.cursor.as_deref() != command.expected_cursor {
            return Err(InboxError::ScanConflict);
        }
        match ObserveInbox::decide(state, &command.observation)? {
            Decision::Events(events) => Ok(Decision::Events(events)),
            Decision::Act(_) => Err(InboxError::Invalid("inbox act intent")),
            _ => Err(InboxError::Invalid("inbox decision")),
        }
    }
}

impl Decider for AcknowledgeInbox {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.issue_id
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let item = state.items.get(&command.issue_id).ok_or(InboxError::Missing)?;
        if command.if_revision.is_some_and(|revision| revision != item.revision) {
            return Err(InboxError::RevisionConflict);
        }
        let through = command.through_revision.unwrap_or(item.revision);
        if through > item.revision {
            return Err(InboxError::Invalid("acknowledgement revision"));
        }
        if !item.reasons.values().any(|reason| reason.revision <= through) {
            return Err(InboxError::NoAttention);
        }
        Ok(Decision::event(read_event(&command.issue_id, through)))
    }
}

impl Decider for DismissInbox {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.issue_id
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let item = state.items.get(&command.issue_id).ok_or(InboxError::Missing)?;
        if command.if_revision.is_some_and(|revision| revision != item.revision) {
            return Err(InboxError::RevisionConflict);
        }
        let through = command.through_revision.unwrap_or(item.revision);
        if through > item.revision {
            return Err(InboxError::Invalid("dismissal revision"));
        }
        if item.dismissed && through >= item.revision {
            return Err(InboxError::NoAttention);
        }
        Ok(Decision::event(dismissed_event(&command.issue_id, through)))
    }
}

impl Decider for SnoozeInbox {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.issue_id
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let item = state.items.get(&command.issue_id).ok_or(InboxError::Missing)?;
        if command.if_revision.is_some_and(|revision| revision != item.revision) {
            return Err(InboxError::RevisionConflict);
        }
        if item.snooze_until_ms == (command.until_ms > 0).then_some(command.until_ms) {
            return Err(InboxError::NoAttention);
        }
        Ok(Decision::event(snoozed_event(&command.issue_id, command.until_ms)))
    }
}

impl Decider for ScheduleInboxReminder<'_> {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.issue_id
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if let Some(reminder) = state
            .items
            .get(command.issue_id)
            .and_then(|item| item.reminder.as_ref())
            && reminder.id == command.reminder_id
        {
            if reminder.remind_at_ms == command.remind_at_ms && !reminder.surfaced {
                return Err(InboxError::NoAttention);
            }
            return Err(InboxError::RevisionConflict);
        }
        Ok(Decision::event(reminder_scheduled_event(
            command.issue_id,
            command.reminder_id,
            command.remind_at_ms,
        )))
    }
}

impl Decider for SurfaceInboxReminder {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.issue_id
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let item = state.items.get(&command.issue_id).ok_or(InboxError::Missing)?;
        let reminder = item
            .reminder
            .as_ref()
            .filter(|reminder| reminder.is_pending(&command.reminder_id))
            .ok_or(InboxError::ReminderMissing)?;
        if reminder.remind_at_ms > command.now_ms {
            return Err(InboxError::ReminderNotDue);
        }
        if item.snoozed_at(command.now_ms) {
            return Err(InboxError::Snoozed);
        }
        let revision = item.revision.saturating_add(1);
        let reason = InboxReason {
            kind: InboxReasonKind::Reminder,
            key: format!("reminder:{}", reminder.id),
            source_id: reminder.id.clone(),
            actor: String::new(),
            comment_id: None,
            cursor: String::new(),
            preview: "Reminder".into(),
            occurred_at_ms: command.now_ms,
            revision,
        };
        Ok(Decision::event(reminder_surfaced_event(
            &command.issue_id,
            &reminder.id,
            revision,
            &reason,
        )))
    }
}

impl Decider for SuppressInboxReminder {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.issue_id
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let item = state.items.get(&command.issue_id).ok_or(InboxError::Missing)?;
        let reminder = item.reminder.as_ref().ok_or(InboxError::ReminderMissing)?;
        if command
            .reminder_id
            .as_ref()
            .is_some_and(|reminder_id| reminder_id != &reminder.id)
        {
            return Err(InboxError::ReminderMissing);
        }
        Ok(Decision::event(reminder_suppressed_event(
            &command.issue_id,
            &reminder.id,
        )))
    }
}

impl Decider for RetractInboxReview {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.issue_id
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let item = state.items.get(&command.issue_id).ok_or(InboxError::Missing)?;
        let active = item
            .reasons
            .values()
            .any(|reason| reason.kind == InboxReasonKind::ReviewRequest && reason.source_id == command.source_id);
        let should_retract = match item.review_revisions.get(&command.source_id) {
            Some(revision) => *revision < command.revision || (*revision == command.revision && active),
            None => active,
        };
        if !should_retract {
            return Err(InboxError::NoAttention);
        }
        Ok(Decision::event(review_retracted_event(
            &command.issue_id,
            &command.source_id,
            command.revision,
        )))
    }
}

impl Decider for AdvanceInboxScan<'_> {
    type StreamId = str;
    type State = InboxState;
    type Event = v1::InboxEvent;
    type DecideError = InboxError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        "inbox"
    }

    fn decide(state: Active<InboxState>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.cursor.as_deref() != command.expected_cursor {
            return Err(InboxError::ScanConflict);
        }
        if state.cursor.as_deref() == Some(command.cursor) {
            return Err(InboxError::NoAttention);
        }
        Ok(Decision::event(scan_event(command.cursor)))
    }
}

fn attention_event(
    command: &InboxObservation,
    revision: u64,
    reasons: Vec<InboxReason>,
    wake: bool,
    review: (&str, u64, bool),
) -> v1::InboxEvent {
    event(InboxEventCase::AttentionObserved(Box::new(
        v1::InboxAttentionObserved {
            issue_id: command.issue_id.clone(),
            source_key: command.source_key.clone(),
            revision,
            reasons: reasons.iter().map(reason_proto).collect(),
            assignees: command
                .assignees
                .as_ref()
                .map(|values| values.iter().cloned().collect())
                .unwrap_or_default(),
            assignees_known: command.assignees.is_some(),
            mention_origin: command.mention_origin.clone().unwrap_or_default(),
            mentioned: command.mentioned,
            wake,
            review_source_id: review.0.to_owned(),
            review_revision: review.1,
            review_active: review.2,
        },
    )))
}

pub(crate) fn scan_event(cursor: &str) -> v1::InboxEvent {
    event(InboxEventCase::ScanAdvanced(Box::new(v1::InboxScanAdvanced {
        cursor: cursor.to_owned(),
    })))
}

pub(crate) fn read_event(issue_id: &str, through_revision: u64) -> v1::InboxEvent {
    event(InboxEventCase::Read(Box::new(v1::InboxRead {
        issue_id: issue_id.to_owned(),
        through_revision,
    })))
}

pub(crate) fn dismissed_event(issue_id: &str, through_revision: u64) -> v1::InboxEvent {
    event(InboxEventCase::Dismissed(Box::new(v1::InboxDismissed {
        issue_id: issue_id.to_owned(),
        through_revision,
    })))
}

pub(crate) fn snoozed_event(issue_id: &str, until_ms: u64) -> v1::InboxEvent {
    event(InboxEventCase::Snoozed(Box::new(v1::InboxSnoozed {
        issue_id: issue_id.to_owned(),
        until_ms,
    })))
}

pub(crate) fn reminder_scheduled_event(issue_id: &str, reminder_id: &str, remind_at_ms: u64) -> v1::InboxEvent {
    event(InboxEventCase::ReminderScheduled(Box::new(
        v1::InboxReminderScheduled {
            issue_id: issue_id.to_owned(),
            reminder_id: reminder_id.to_owned(),
            remind_at_ms,
        },
    )))
}

pub(crate) fn reminder_surfaced_event(
    issue_id: &str,
    reminder_id: &str,
    revision: u64,
    reason: &InboxReason,
) -> v1::InboxEvent {
    event(InboxEventCase::ReminderSurfaced(Box::new(v1::InboxReminderSurfaced {
        issue_id: issue_id.to_owned(),
        reminder_id: reminder_id.to_owned(),
        revision,
        reason: reason_proto(reason).into(),
    })))
}

pub(crate) fn reminder_suppressed_event(issue_id: &str, reminder_id: &str) -> v1::InboxEvent {
    event(InboxEventCase::ReminderSuppressed(Box::new(
        v1::InboxReminderSuppressed {
            issue_id: issue_id.to_owned(),
            reminder_id: reminder_id.to_owned(),
        },
    )))
}

pub(crate) fn review_retracted_event(issue_id: &str, source_id: &str, revision: u64) -> v1::InboxEvent {
    event(InboxEventCase::ReviewRetracted(Box::new(v1::InboxReviewRetracted {
        issue_id: issue_id.to_owned(),
        source_id: source_id.to_owned(),
        revision,
    })))
}

#[cfg(test)]
mod tests;
