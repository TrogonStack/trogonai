//! One child, as a chat surface draws it.
//!
//! The last of those is why the type carries a parameter. A turn's live,
//! uncommitted presentation is [`LivePresentation`], which is generic in the
//! event it holds because `WorkerEvent` lives in `trogonai-harness-agent`, on the far side of
//! a dependency cycle from here. This projection reads only one thing out of an
//! event, whether it is a tool lifecycle event, so that one thing is
//! [`LiveLifecycleEvent`] and the crate that owns the variants writes the
//! implementation.

use trogonai_harness_output::tool_activity::{ActivityProjection, Tone};
use trogonai_harness_session::child_store::{ChildStoreError, SessionChildCapability};
use trogonai_harness_session::history_page::LoadHistoryPageError;
use trogonai_harness_session::listing::load_history_page;
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::{SessionId, ToolLifecycleEvent, ToolOutcomeKind};

use crate::communication::ToolActivityPhase;
use crate::configuration::Configuration;
use crate::execution::presentation::LivePresentation;
use crate::lifecycle::{Mode, State};
use crate::ui_projection::{
    Activity, CHILD_HISTORY_PAGE_LIMIT, ChildChatPage, ChildMessage, ChildUnavailable, MAX_ACTIVITY, activity_summary,
    clone_latest_failure_reason, delivery_matches_work, history_contains_work_id, project_child_messages,
    project_turn_sources,
};
use crate::{communication_store, control_store};

/// What a live event is worth to a chat surface drawing a running turn.
///
/// Naming `WorkerEvent` here would close the `trogonai-harness-agent` to
/// `trogonai-harness-tools` to `trogonai-harness-subagent` cycle, so the event answers the
/// question instead of being taken apart by the answer.
pub trait LiveLifecycleEvent {
    /// The tool lifecycle this event carries, when it carries one.
    fn tool_lifecycle(&self) -> Option<&ToolLifecycleEvent>;
}

/// What became of a tool call, as an activity row should read it.
const fn outcome_tone(kind: ToolOutcomeKind) -> Tone {
    match kind {
        ToolOutcomeKind::Completed => Tone::Success,
        ToolOutcomeKind::Denied | ToolOutcomeKind::Cancelled | ToolOutcomeKind::Failed => Tone::Danger,
        ToolOutcomeKind::Deferred => Tone::Thinking,
        ToolOutcomeKind::Unknown => Tone::Warning,
    }
}

/// Where a tool call had got to, as an activity row should read it.
const fn phase_tone(phase: ToolActivityPhase) -> Tone {
    match phase {
        ToolActivityPhase::Started => Tone::Thinking,
        ToolActivityPhase::Succeeded => Tone::Success,
        ToolActivityPhase::Failed | ToolActivityPhase::Denied => Tone::Danger,
    }
}

/// The activity row one lifecycle event asks for, when it asks for one.
///
/// `TurnFinished` is the one variant that says nothing about what the turn is
/// doing now, so it is passed over in favour of whatever came before it.
fn lifecycle_projection(lifecycle: &ToolLifecycleEvent) -> Option<ActivityProjection> {
    let projection = match lifecycle {
        ToolLifecycleEvent::Provisional(tool) => ActivityProjection::turn_thinking(
            tool.tool_name.as_ref().map_or("tool", |name| name.as_str()),
            Tone::Thinking,
        ),
        ToolLifecycleEvent::AuthoritativeStarted(tool) => {
            ActivityProjection::turn_thinking(tool.tool_name.as_str(), Tone::Thinking)
        }
        ToolLifecycleEvent::Progress { text, .. } => ActivityProjection::turn_thinking(text.as_str(), Tone::Thinking),
        ToolLifecycleEvent::Terminal(tool) => {
            ActivityProjection::turn_thinking(tool.outcome.summary.as_str(), outcome_tone(tool.outcome.kind))
        }
        ToolLifecycleEvent::TurnFinished(_) => return None,
    };
    Some(projection)
}

/// One child, with everything a chat surface draws it from.
///
/// Every field is owned, so a reader holds a whole answer rather than a handle
/// on to state that may move underneath it.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildChat<E> {
    /// Which child this is.
    pub child_id: SessionId,
    /// Whose child it is, when it is anybody's.
    pub parent_id: Option<SessionId>,
    /// Whether it stops after one turn.
    pub mode: Mode,
    /// What it is doing.
    pub state: State,
    /// Which version of the child the record describes.
    pub generation: u64,
    /// What it was set up to be.
    pub configuration: Configuration,
    /// Whether the execution owner has live work for it that its own record
    /// does not yet show.
    pub external_busy: bool,
    /// Why it last failed, when it last failed.
    pub failure_reason: Option<String>,
    /// What it has been asked and has not yet folded into history.
    pub messages: Vec<ChildMessage>,
    /// What it reported doing, oldest first.
    pub activity: Vec<Activity>,
    /// What the turn in flight has said so far, when one is in flight.
    pub live: Option<LivePresentation<E>>,
    /// The page of history this was loaded with, until somebody takes it.
    pub page: Option<ChildChatPage>,
}

impl<E> ChildChat<E> {
    /// Takes the history page out of this chat, leaving none behind.
    ///
    /// Here the page is an [`Option`] either way, so the caller that has already put it in a
    /// cache is told it is gone rather than being trusted to remember.
    pub fn take_page(&mut self) -> Option<ChildChatPage> {
        self.page.take()
    }

    /// Whether this child can still be sent anything.
    #[must_use]
    pub fn messageable(&self) -> bool {
        self.mode == Mode::Persistent && self.state != State::Archived
    }

    /// Whether this child is doing something.
    ///
    /// A child the execution owner is running counts as busy even when its own
    /// record has not caught up, which is the case a reader would otherwise
    /// draw as idle for as long as the write takes.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.external_busy || matches!(self.state, State::Queued | State::Running | State::AwaitingApproval)
    }
}

impl<E: LiveLifecycleEvent> ChildChat<E> {
    /// What the activity row for this child should say.
    ///
    /// `worker_status_projection` is what the surface already knows about the
    /// turn from its own worker, and it wins outright: it is the more recent
    /// of the two, and a retained idle presentation must never be drawn over
    /// it. Failing that, an idle child says nothing, and a busy one is read
    /// backwards from its newest lifecycle event to the last tool it reported.
    ///
    /// This returns an owned projection, so the answer outlives the chat it came from.
    #[must_use]
    pub fn activity_projection(&self, worker_status_projection: Option<ActivityProjection>) -> ActivityProjection {
        if let Some(projection) = worker_status_projection {
            return projection;
        }
        if !self.busy() {
            return ActivityProjection::None;
        }
        let Some(live) = self.live.as_ref() else {
            return ActivityProjection::None;
        };
        for event in live.events.iter().rev() {
            if let Some(lifecycle) = event.tool_lifecycle()
                && let Some(projection) = lifecycle_projection(lifecycle)
            {
                return projection;
            }
        }
        if let Some(tool) = live.tools.last() {
            return ActivityProjection::turn_thinking(tool.tool_name.as_str(), phase_tone(tool.phase));
        }
        ActivityProjection::None
    }
}

/// What came of asking for one child's chat.
#[derive(Debug, Clone, PartialEq)]
pub enum ChildChatLoadResult<E> {
    /// The child, as a surface draws it.
    ///
    /// Boxed because it is far larger than either of the two answers that say
    /// there is no chat, and every caller matches on all three.
    Chat(Box<ChildChat<E>>),
    /// The cursor asked for names a page the child's history no longer has,
    /// so the caller should start again at the live edge.
    StaleCursor,
    /// The child could not be read.
    Unavailable(ChildUnavailable),
}

/// What the surface running a child's turns knows that the child's record does
/// not.
///
/// They are one trait rather than two because a caller able to answer one and not the other
/// could only draw a child as idle while something else holds it busy, or as busy with nothing
/// to show, and neither is a state worth being able to write down.
pub trait LiveChildOwner<E> {
    /// Whether something outside this process is holding the child busy.
    fn external_busy(&self, child_id: &SessionId) -> bool;

    /// What the child is saying right now, when a turn of its is live here.
    fn live_presentation(&self, child_id: &SessionId) -> Option<LivePresentation<E>>;
}

/// What a child reported to `target_id`, oldest first, bounded to the newest
/// [`MAX_ACTIVITY`] entries.
///
/// Deliveries belonging to `live_work_id` are left out. That work is still
/// running and the live presentation already draws it, so counting it here
/// would show one turn twice.
///
/// A child with no communication record yet has nothing to report and comes
/// back empty, which is why this reads the record optionally rather than
/// treating its absence as a refusal.
///
/// # Errors
///
/// Returns [`communication_store::LoadError`] when the child has a record that
/// would not read back.
pub async fn project_child_activity(
    capability: &mut SessionChildCapability,
    child_id: &SessionId,
    target_id: &SessionId,
    live_work_id: Option<&str>,
) -> Result<Vec<Activity>, communication_store::LoadError> {
    let mut store = communication_store::Store::new(capability, child_id.clone());
    let Some(ledger) = store.load_optional().await? else {
        return Ok(Vec::new());
    };
    let relevant = || {
        ledger
            .deliveries()
            .iter()
            .filter(|delivery| delivery.target_id == *target_id && !delivery_matches_work(delivery, live_work_id))
    };
    let skip = relevant().count().saturating_sub(MAX_ACTIVITY);
    Ok(relevant()
        .skip(skip)
        .map(|delivery| Activity {
            sequence: delivery.sequence,
            revision: delivery.revision,
            timestamp_ms: delivery.timestamp_ms,
            kind: delivery.payload.kind(),
            summary: activity_summary(&delivery.payload),
        })
        .collect())
}

/// Why a page of the child's own history could not be read.
const fn history_page_refusal(error: &LoadHistoryPageError) -> Option<ChildUnavailable> {
    match error {
        LoadHistoryPageError::StaleHistoryPageCursor => None,
        LoadHistoryPageError::SessionNotFound => Some(ChildUnavailable::NotFound),
        LoadHistoryPageError::InvalidSessionId
        | LoadHistoryPageError::InvalidHistoryPageLimit
        | LoadHistoryPageError::InvalidHistoryPageCursor
        | LoadHistoryPageError::SessionPathUnsafe => Some(ChildUnavailable::Invalid),
        LoadHistoryPageError::UnsupportedSessionFormat | LoadHistoryPageError::CorruptSession => {
            Some(ChildUnavailable::Unreadable)
        }
        LoadHistoryPageError::SessionStoreUnavailable => Some(ChildUnavailable::StoreFailure),
    }
}

/// Why the read-only hold on the child's control record could not be taken.
const fn control_hold_refusal(error: &SubagentControlError) -> ChildUnavailable {
    match error {
        SubagentControlError::Open(SessionOpenError::NotFound) => ChildUnavailable::NotFound,
        SubagentControlError::Open(SessionOpenError::PathUnsafe)
        | SubagentControlError::ChildStore(ChildStoreError::PathUnsafe) => ChildUnavailable::Invalid,
        _ => ChildUnavailable::StoreFailure,
    }
}

/// Why the child's control record would not read back.
const fn control_record_refusal(error: &control_store::LoadError) -> ChildUnavailable {
    match error {
        control_store::LoadError::NotFound => ChildUnavailable::NotFound,
        control_store::LoadError::Invalid
        | control_store::LoadError::UnsupportedSchema(_)
        | control_store::LoadError::TooLarge => ChildUnavailable::Unreadable,
        control_store::LoadError::Child(ChildStoreError::PathUnsafe) => ChildUnavailable::Invalid,
        control_store::LoadError::Child(_) => ChildUnavailable::StoreFailure,
    }
}

/// Reads one child as a chat surface draws it.
///
/// This is the only producer of [`ChildChat`]. It is a type over the sessions
/// rather than a free function so that the store it reads is fixed once, the
/// way [`crate::parent_delivery_projector::Projector`] fixes it.
#[derive(Debug)]
pub struct ChildChatLoader<'sessions> {
    /// The sessions whose history and control records this reads.
    sessions: &'sessions SessionStore,
}

impl<'sessions> ChildChatLoader<'sessions> {
    /// The loader over these sessions.
    #[must_use]
    pub const fn new(sessions: &'sessions SessionStore) -> Self {
        Self { sessions }
    }

    /// One child, as of now: a bounded page of its history with each turn's
    /// source resolved, what it has been asked and has not yet done, what it
    /// reported to `root_id`, and what it is saying this moment.
    ///
    /// `owner` is what the surface running the child's turns knows. Without one
    /// the child is read entirely from what is written down, which is what a
    /// reader outside the process that runs it sees.
    ///
    /// Nothing here fails outward. Every refusal is one of the three answers in
    /// [`ChildChatLoadResult`], because a chat surface that cannot say why it
    /// has no chat is worse than one that says the child is unreadable.
    pub async fn load<E>(
        &self,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        owner: Option<&dyn LiveChildOwner<E>>,
        child_id: &SessionId,
        cursor: Option<&str>,
    ) -> ChildChatLoadResult<E> {
        let history = match load_history_page(self.sessions, child_id, cursor, CHILD_HISTORY_PAGE_LIMIT, host).await {
            Ok(history) => history,
            Err(error) => {
                return history_page_refusal(&error).map_or(ChildChatLoadResult::StaleCursor, |reason| {
                    ChildChatLoadResult::Unavailable(reason)
                });
            }
        };

        let mut capability = match self.sessions.open_subagent_control_read_only(child_id).await {
            Ok(capability) => capability,
            Err(error) => {
                return ChildChatLoadResult::Unavailable(control_hold_refusal(&error));
            }
        };

        let record = match control_store::Store::new(&mut capability, child_id.clone())
            .load()
            .await
        {
            Ok(record) => record,
            Err(error) => {
                return ChildChatLoadResult::Unavailable(control_record_refusal(&error));
            }
        };

        let sources = project_turn_sources(&history.turns, &record.queue);
        let messages = project_child_messages(&history.turns, &record.queue);

        let live = owner
            .and_then(|owner| owner.live_presentation(child_id))
            .filter(|live| !history_contains_work_id(&history.turns, live.work_id.as_str()));

        let activity = match project_child_activity(
            &mut capability,
            child_id,
            root_id,
            live.as_ref().map(|live| live.work_id.as_str()),
        )
        .await
        {
            Ok(activity) => activity,
            Err(_) => {
                return ChildChatLoadResult::Unavailable(ChildUnavailable::Unreadable);
            }
        };

        ChildChatLoadResult::Chat(Box::new(ChildChat {
            child_id: record.child_id,
            parent_id: record.parent_id,
            mode: record.mode,
            state: record.state,
            generation: record.generation,
            configuration: record.configuration,
            external_busy: owner.is_some_and(|owner| owner.external_busy(child_id)),
            failure_reason: clone_latest_failure_reason(&record.events),
            messages,
            activity,
            live,
            page: Some(ChildChatPage { history, sources }),
        }))
    }
}

#[cfg(test)]
mod tests;
