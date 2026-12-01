//! What one child looks like from outside, in one bounded answer.
//!
//! An inspection is the read side of the manager. It answers out of the child's
//! own control record, and out of two things that live beside it: the session's
//! transcript, and the ledger of what its tools did. Those two are read
//! best-effort. A child whose transcript will not open is still a child worth
//! describing, so a source that refuses costs the caller that section and a word
//! saying why, never the answer.
//!
//! Two things are bounded here rather than left to the record. The page of
//! messages and events is cut by the same cursor rules the rest of the crate
//! uses, so a long-running child does not answer with everything it has ever
//! done. And the transcript text is cut twice over: no single turn contributes
//! more than [`MAX_INSPECTED_HISTORY_FIELD_BYTES`], and no answer carries more
//! than [`MAX_INSPECTED_HISTORY_TEXT_BYTES`] of turn text in total, oldest turns
//! giving way first. What was cut is said, so a reader knows it is looking at a
//! prefix.
//!
//! Reading a child that is not the caller's own goes through the same ancestry
//! locks a change does. The caller says which root it is under, every record
//! from the target up to that root is locked in a fixed order, and the tree is
//! read once under those locks. A tree that moved between naming the records and
//! holding them is retried once, because that race resolves; a second one is
//! answered as a tree that changed.

use trogonai_harness_session::HistoryPage;
use trogonai_harness_session::history_page::LoadHistoryPageError;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{SessionId, WorkId};

use crate::command::{InspectCommand, InspectSection};
use crate::communication::{ActivityToolName, DeliveryPayload, ToolActivityPhase};
use crate::communication_store;
use crate::configuration::Configuration;

use crate::event::{Event, EventKind};
use crate::lifecycle::State;
use crate::name::OperationId;
use crate::paging::{Cursor, PageDecision, PageLimit};
use crate::queue::{QueueStatus, QueuedMessage};
use crate::text::CancellationReason;

use super::failure::{Failure, FailureCode};
use super::locks::{LockedSet, TargetAuthorizationDecision, load_locked_graph, target_authorization_decision};
use super::{Context, Manager, TargetAuthorization};

mod constants;

use constants::{MAX_INSPECTED_HISTORY_FIELD_BYTES, MAX_INSPECTED_HISTORY_TEXT_BYTES};

/// What kind of turn a line of transcript was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectedHistoryKind {
    /// The child was asked something and answered.
    Conversation,
    /// The turn stopped before it finished.
    Interrupted,
    /// The turn stands for turns that were folded into a summary.
    CompactedSummary,
}

impl InspectedHistoryKind {
    /// The word a reader is shown this kind as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Interrupted => "interrupted",
            Self::CompactedSummary => "compacted_summary",
        }
    }
}

/// As much of one side of a turn as an inspection carries.
///
/// One value here, because text that was cut and the fact that it was cut are one fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedText {
    /// The text, up to what the budget allowed.
    pub text: String,
    /// Whether there was more of it than this.
    pub truncated: bool,
}

impl InspectedText {
    /// As much of `full` as `budget` allows, without splitting a character.
    fn of(full: &str, budget: usize) -> Self {
        let retained = trogonai_harness_text::boundary::prefix_by_bytes(full, budget);
        Self {
            text: retained.to_owned(),
            truncated: retained.len() != full.len(),
        }
    }
}

/// One turn of a child's transcript, as an inspection carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedHistoryTurn {
    /// What kind of turn it was.
    pub kind: InspectedHistoryKind,
    /// The unit of work it belongs to, when it belongs to one.
    pub work_id: Option<WorkId>,
    /// What was asked.
    pub user: Option<InspectedText>,
    /// What was answered.
    pub assistant: Option<InspectedText>,
}

/// Why a section of an inspection is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectionSourceError {
    /// There is nothing filed under that name.
    NotFound,
    /// What is filed there is not what it should be.
    Invalid,
    /// It could not be reached.
    Unavailable,
}

impl InspectionSourceError {
    /// The word a reader is shown this as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Invalid => "invalid",
            Self::Unavailable => "unavailable",
        }
    }
}

/// One thing a child's tools did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedToolActivity {
    /// Where this sits in the order the child produced things.
    pub sequence: u64,
    /// Which revision of the ledger introduced it.
    pub revision: u64,
    /// When it happened.
    pub timestamp_ms: UnixMillis,
    /// The unit of work it belongs to, when it belongs to one.
    pub work_id: Option<OperationId>,
    /// What the child called the tool.
    pub tool_name: ActivityToolName,
    /// Where the call had got to.
    pub phase: ToolActivityPhase,
}

/// The last thing that went wrong that nothing has superseded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkFailure {
    /// Which unit of work failed.
    pub work_item_id: OperationId,
    /// What it said went wrong.
    pub reason: CancellationReason,
}

/// The most recent failure a child's events still stand behind.
///
/// Events are read newest first and the first one that settles the question
/// answers it: a failure with something to say about it is the answer, and any
/// other way of finishing means the child is no longer in a failed state. A
/// failure with nothing to say about it is passed over rather than reported as a
/// failure nobody can act on.
#[must_use]
pub fn latest_work_failure(events: &[Event]) -> Option<WorkFailure> {
    for event in events.iter().rev() {
        let EventKind::WorkTransition {
            work_item_id,
            current,
            reason,
            ..
        } = &event.kind
        else {
            continue;
        };
        match current {
            QueueStatus::Failed => {
                let Some(reason) = reason else { continue };
                return Some(WorkFailure {
                    work_item_id: work_item_id.clone(),
                    reason: reason.clone(),
                });
            }
            QueueStatus::Completed | QueueStatus::Cancelled | QueueStatus::Interrupted => {
                return None;
            }
            QueueStatus::Pending | QueueStatus::Running | QueueStatus::AwaitingApproval => continue,
        }
    }
    None
}

/// What one child looks like from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    /// Which child.
    pub child_id: SessionId,
    /// Which version of it this describes.
    pub generation: u64,
    /// Whether what it can say about itself has gaps the caller should know of.
    pub restart_required: bool,
    /// What it is doing, when that was asked for.
    pub status: Option<State>,
    /// What it was set up to be, when that was asked for.
    pub configuration: Option<Configuration>,
    /// Whether who its parent is was asked for.
    pub relationship_selected: bool,
    /// Whose child it is.
    pub parent_id: Option<SessionId>,
    /// The queued turns on this page.
    pub messages: Vec<QueuedMessage>,
    /// The transcript turns this answer carries.
    pub history: Vec<InspectedHistoryTurn>,
    /// How many turns the transcript held when it was read.
    pub history_len: Option<usize>,
    /// Whether there is more transcript than this.
    pub history_truncated: bool,
    /// Why there is no transcript, when there is none.
    pub history_error: Option<InspectionSourceError>,
    /// The events on this page.
    pub events: Vec<Event>,
    /// Whether what its tools did was asked for.
    pub tool_activity_selected: bool,
    /// What its tools did.
    pub tool_activity: Vec<InspectedToolActivity>,
    /// Whether its tools did more than this.
    pub tool_activity_truncated: bool,
    /// Why there is no tool activity, when there is none.
    pub tool_activity_error: Option<InspectionSourceError>,
    /// The last thing that went wrong, when something did.
    pub failure: Option<WorkFailure>,
    /// Where the next page starts, when there is one.
    pub next_cursor: Option<Cursor>,
    /// The worktree an isolated child works in, on the first page of an
    /// inspection that asked for its status or configuration.
    pub worktree: Option<crate::child_worktree::ChildWorktree>,
}

impl Inspection {
    /// An answer that says only that the caller should ask again from the start.
    fn restart(child_id: SessionId, generation: u64) -> Self {
        Self {
            child_id,
            generation,
            restart_required: true,
            status: None,
            configuration: None,
            relationship_selected: false,
            parent_id: None,
            messages: Vec::new(),
            history: Vec::new(),
            history_len: None,
            history_truncated: false,
            history_error: None,
            events: Vec::new(),
            tool_activity_selected: false,
            tool_activity: Vec::new(),
            tool_activity_truncated: false,
            tool_activity_error: None,
            failure: None,
            next_cursor: None,
            worktree: None,
        }
    }
}

/// What came of reading a child's transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct HistoryProjection {
    /// The turns, oldest first.
    turns: Vec<InspectedHistoryTurn>,
    /// How many turns the transcript held.
    history_len: Option<usize>,
    /// Whether there is more of it than this.
    truncated: bool,
    /// Why there is none, when there is none.
    source_error: Option<InspectionSourceError>,
}

/// What came of reading what a child's tools did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ToolActivityProjection {
    /// What the tools did, oldest first.
    activity: Vec<InspectedToolActivity>,
    /// Whether they did more than this.
    truncated: bool,
    /// Why there is none, when there is none.
    source_error: Option<InspectionSourceError>,
}

/// The parts of one transcript turn an inspection reads.
struct HistoryTurnView<'turn> {
    /// What kind of turn it was.
    kind: InspectedHistoryKind,
    /// The unit of work it belongs to.
    work_id: Option<&'turn WorkId>,
    /// What was asked.
    user: Option<&'turn str>,
    /// What was answered.
    assistant: Option<&'turn str>,
}

impl Manager<'_> {
    /// What one child looks like from outside.
    ///
    /// # Errors
    ///
    /// [`FailureCode::ChildUnavailable`] when the caller has no standing to read
    /// that child, [`FailureCode::GraphChanged`] when the tree kept moving under
    /// the read, and whatever the child's own record refuses to be read as.
    pub async fn inspect(
        &self,
        host: &SessionHost<'_>,
        command: &InspectCommand,
        context: &Context,
    ) -> Result<Inspection, Failure> {
        match &context.target_authorization {
            TargetAuthorization::None => self.inspect_unrestricted(host, command).await,
            TargetAuthorization::AttachedToRoot(root_id) => {
                self.inspect_authorized(host, command, &context.actor_id, root_id).await
            }
        }
    }

    /// The child's own record, read without asking who wants it.
    async fn inspect_unrestricted(
        &self,
        host: &SessionHost<'_>,
        command: &InspectCommand,
    ) -> Result<Inspection, Failure> {
        let mut capability = self
            .backend
            .read(&command.id)
            .await
            .map_err(|error| Failure::execute(FailureCode::from(error)))?;
        self.inspect_with_capability(host, command, capability.as_mut()).await
    }

    /// The child's record, read only if the caller shares its root.
    ///
    /// Two attempts, because a tree that moved between naming the records to
    /// lock and holding them is a race that resolves. A tree that moves twice is
    /// answered as one that changed rather than walked again.
    async fn inspect_authorized(
        &self,
        host: &SessionHost<'_>,
        command: &InspectCommand,
        actor_id: &SessionId,
        root_id: &SessionId,
    ) -> Result<Inspection, Failure> {
        for _ in 0..2 {
            if let Some(inspection) = self
                .inspect_authorized_attempt(host, command, actor_id, root_id)
                .await?
            {
                return Ok(inspection);
            }
        }
        Err(Failure::execute(FailureCode::GraphChanged))
    }

    /// One attempt at that, or [`None`] when the tree moved under it.
    async fn inspect_authorized_attempt(
        &self,
        host: &SessionHost<'_>,
        command: &InspectCommand,
        actor_id: &SessionId,
        root_id: &SessionId,
    ) -> Result<Option<Inspection>, Failure> {
        let mut lock_ids = self
            .discover_target_authorization_lock_ids(&command.id)
            .await
            .map_err(Failure::execute)?;
        lock_ids.sort_unstable();

        let mut locked = LockedSet::acquire(self.backend, host, &lock_ids)
            .await
            .map_err(Failure::execute)?;
        let edges = load_locked_graph(&mut locked)
            .await
            .map_err(|error| Failure::execute(FailureCode::from(error)))?;
        match target_authorization_decision(&edges, &command.id, actor_id, root_id) {
            TargetAuthorizationDecision::Authorized => {}
            TargetAuthorizationDecision::Unauthorized => {
                return Err(Failure::execute(FailureCode::ChildUnavailable));
            }
            TargetAuthorizationDecision::GraphChanged => return Ok(None),
        }

        let Some(target) = locked.find(&command.id) else {
            return Err(Failure::execute(FailureCode::GraphChanged));
        };
        self.inspect_with_capability(host, command, target.as_mut())
            .await
            .map(Some)
    }

    /// The answer itself, read through a hold somebody else decided to give.
    async fn inspect_with_capability(
        &self,
        host: &SessionHost<'_>,
        command: &InspectCommand,
        capability: &mut dyn crate::scheduler_persistence::SchedulerTransaction,
    ) -> Result<Inspection, Failure> {
        let record = capability
            .control()
            .load()
            .await
            .map_err(|error| Failure::execute(FailureCode::from(error)))?;

        let includes_messages = command.sections.contains(&InspectSection::Messages);
        let includes_events = command.sections.contains(&InspectSection::Events);
        let total = if includes_messages { record.queue.len() } else { 0 }
            + if includes_events { record.events.len() } else { 0 };
        let PageDecision::Page(window) =
            crate::paging::decide_page(total, record.generation, command.cursor, command.limit)
        else {
            return Ok(Inspection::restart(record.child_id, record.generation));
        };

        let mut messages = Vec::new();
        let mut events = Vec::new();
        let mut combined_index = 0;
        if includes_messages {
            for message in &record.queue {
                if combined_index >= window.start && combined_index < window.end {
                    messages.push(message.clone());
                }
                combined_index += 1;
            }
        }
        if includes_events {
            for event in &record.events {
                if combined_index >= window.start && combined_index < window.end {
                    events.push(event.clone());
                }
                combined_index += 1;
            }
        }

        let first_page = command.cursor.is_none();
        let history = if includes_messages && first_page {
            self.load_inspected_history(host, &record.child_id, command.limit).await
        } else {
            HistoryProjection::default()
        };
        let tool_activity = if command.sections.contains(&InspectSection::ToolActivity) && first_page {
            load_inspected_tool_activity(capability, &record.child_id, command.limit).await
        } else {
            ToolActivityProjection::default()
        };
        let failure = if (command.sections.contains(&InspectSection::Status) || includes_messages) && first_page {
            latest_work_failure(&record.events)
        } else {
            None
        };

        let worktree = if first_page
            && (command.sections.contains(&InspectSection::Status)
                || command.sections.contains(&InspectSection::Configuration))
        {
            record.worktree.clone()
        } else {
            None
        };
        Ok(Inspection {
            worktree,
            child_id: record.child_id,
            generation: record.generation,
            restart_required: record.events_evicted_through != 0 || record.queue_evicted,
            status: command
                .sections
                .contains(&InspectSection::Status)
                .then_some(record.state),
            configuration: command
                .sections
                .contains(&InspectSection::Configuration)
                .then_some(record.configuration),
            relationship_selected: command.sections.contains(&InspectSection::Relationship),
            parent_id: command
                .sections
                .contains(&InspectSection::Relationship)
                .then_some(record.parent_id)
                .flatten(),
            messages,
            history: history.turns,
            history_len: history.history_len,
            history_truncated: history.truncated,
            history_error: history.source_error,
            events,
            tool_activity_selected: command.sections.contains(&InspectSection::ToolActivity),
            tool_activity: tool_activity.activity,
            tool_activity_truncated: tool_activity.truncated,
            tool_activity_error: tool_activity.source_error,
            failure,
            next_cursor: window.has_more.then_some(Cursor {
                generation: record.generation,
                offset: window.end,
            }),
        })
    }

    /// As much of the child's transcript as an inspection carries.
    ///
    /// Newest turns first into the budget and the list reversed at the end, so
    /// what a reader loses to the budget is the oldest turns rather than the
    /// ones it came for.
    async fn load_inspected_history(
        &self,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        limit: PageLimit,
    ) -> HistoryProjection {
        let page: HistoryPage = match self.backend.history(host, child_id, None, limit.get()).await {
            Ok(page) => page,
            Err(error) => {
                return HistoryProjection {
                    source_error: Some(inspected_history_source_error(&error)),
                    ..HistoryProjection::default()
                };
            }
        };

        let mut turns = Vec::new();
        let mut remaining = MAX_INSPECTED_HISTORY_TEXT_BYTES;
        let mut index = page.turns.len();
        while index > 0 && turns.len() < limit.get() {
            index -= 1;
            let view = history_turn_view(&page.turns[index]);
            if remaining == 0 && (view.user.is_some() || view.assistant.is_some()) {
                break;
            }
            let assistant = view.assistant.map(|assistant| {
                let taken = InspectedText::of(assistant, remaining.min(MAX_INSPECTED_HISTORY_FIELD_BYTES));
                remaining -= taken.text.len();
                taken
            });
            let user = view.user.map(|user| {
                let taken = InspectedText::of(user, remaining.min(MAX_INSPECTED_HISTORY_FIELD_BYTES));
                remaining -= taken.text.len();
                taken
            });
            turns.push(InspectedHistoryTurn {
                kind: view.kind,
                work_id: view.work_id.cloned(),
                user,
                assistant,
            });
        }
        turns.reverse();
        HistoryProjection {
            turns,
            history_len: Some(page.history_len),
            truncated: page.next_cursor.is_some() || index != 0,
            source_error: None,
        }
    }
}

/// Why a transcript could not be read.
fn inspected_history_source_error(error: &LoadHistoryPageError) -> InspectionSourceError {
    match error {
        LoadHistoryPageError::SessionNotFound => InspectionSourceError::NotFound,
        LoadHistoryPageError::InvalidSessionId
        | LoadHistoryPageError::InvalidHistoryPageLimit
        | LoadHistoryPageError::InvalidHistoryPageCursor
        | LoadHistoryPageError::StaleHistoryPageCursor
        | LoadHistoryPageError::UnsupportedSessionFormat
        | LoadHistoryPageError::CorruptSession => InspectionSourceError::Invalid,
        LoadHistoryPageError::SessionPathUnsafe | LoadHistoryPageError::SessionStoreUnavailable => {
            InspectionSourceError::Unavailable
        }
    }
}

/// The parts of one transcript turn an inspection reads.
fn history_turn_view(turn: &HistoryTurn) -> HistoryTurnView<'_> {
    match turn {
        HistoryTurn::Assistant(value) => HistoryTurnView {
            kind: InspectedHistoryKind::Conversation,
            work_id: value.user.work_id.as_ref(),
            user: Some(value.user.text.as_str()),
            assistant: Some(value.assistant.as_str()),
        },
        HistoryTurn::Interrupted(value) => HistoryTurnView {
            kind: InspectedHistoryKind::Interrupted,
            work_id: value.user.work_id.as_ref(),
            user: Some(value.user.text.as_str()),
            assistant: value.assistant.as_deref(),
        },
        HistoryTurn::CompactedSummary(value) => HistoryTurnView {
            kind: InspectedHistoryKind::CompactedSummary,
            work_id: None,
            user: None,
            assistant: Some(value.summary.as_str()),
        },
    }
}

/// The last `limit` things the child's own tools did.
///
/// Only the child's own: a ledger holds what everything in the tree published to
/// this child, and what somebody else's tools did is not what this child did.
async fn load_inspected_tool_activity(
    capability: &mut dyn crate::scheduler_persistence::SchedulerTransaction,
    child_id: &SessionId,
    limit: PageLimit,
) -> ToolActivityProjection {
    let ledger = match capability.ledger().load_optional().await {
        Ok(Some(ledger)) => ledger,
        Ok(None) => return ToolActivityProjection::default(),
        Err(error) => {
            return ToolActivityProjection {
                source_error: Some(match error {
                    communication_store::LoadError::NotFound => InspectionSourceError::NotFound,
                    communication_store::LoadError::Invalid
                    | communication_store::LoadError::UnsupportedSchema(_)
                    | communication_store::LoadError::TooLarge => InspectionSourceError::Invalid,
                    communication_store::LoadError::Child(_) => InspectionSourceError::Unavailable,
                }),
                ..ToolActivityProjection::default()
            };
        }
    };

    let own = ledger.deliveries().iter().filter(|delivery| {
        delivery.source_id == *child_id && matches!(delivery.payload, DeliveryPayload::ToolActivity(_))
    });
    let total = own.clone().count();
    let activity = own
        .skip(total.saturating_sub(limit.get()))
        .map(|delivery| {
            let DeliveryPayload::ToolActivity(tool) = &delivery.payload else {
                unreachable!("the filter kept only tool activity")
            };
            InspectedToolActivity {
                sequence: delivery.sequence,
                revision: delivery.revision,
                timestamp_ms: delivery.timestamp_ms,
                work_id: delivery.work_id.clone(),
                tool_name: tool.tool_name.clone(),
                phase: tool.phase,
            }
        })
        .collect();
    ToolActivityProjection {
        activity,
        truncated: total > limit.get(),
        source_error: None,
    }
}

#[cfg(test)]
mod tests;
