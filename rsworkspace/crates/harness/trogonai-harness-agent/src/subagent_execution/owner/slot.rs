//! One child the owner is running, and what that child is saying while it runs.
//!
//! One piece of the slot is still reached through a shared reference:
//! [`LivePresentationSink`] takes `&self`, because the turn holding it is not
//! the owner. That is a [`RefCell`], following the spool this crate already
//! keeps on the turn path, and it holds `finished` alongside the presentation
//! because the two are only meaningful read together. A slot that finished
//! between the check and the append would otherwise take text into a
//! presentation nobody will read again.
//!
//! `livePresentationEventBytes` lands as `impl LiveEvent for WorkerEvent`
//! rather than as a free function. `LiveEvent` is `trogonai-harness-subagent`'s and
//! `WorkerEvent` is this crate's, so this crate is the only place the two can
//! meet: `trogonai-harness-subagent` cannot name `WorkerEvent` without closing a cycle
//! through `trogonai-harness-tools`, which is why the trait is a parameter there at all.

use std::cell::RefCell;

use trogonai_harness_subagent::communication::ToolActivityPhase;
use trogonai_harness_subagent::execution::presentation::{
    LiveEvent, LivePresentation, LivePresentationSink, LivePresentationState,
};
use trogonai_harness_subagent::execution::recovery::ChildResult;
use trogonai_harness_subagent::ui_projection_chat::LiveChildOwner;
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::{SessionId, ToolName, WorkId};

use super::Owner;
use crate::worker_event::WorkerEvent;

impl LiveEvent for WorkerEvent {
    fn live_byte_cost(&self) -> Option<usize> {
        match self {
            Self::AssistantPresentation(presentation) => Some(presentation.retained_byte_count()),
            Self::AppendUserFeedback(text) | Self::ApiStatusText(text) | Self::RestoreFailedPrompt(text) => {
                Some(text.len())
            }
            Self::CommandOutputComplete(_)
            | Self::ClearRouteRecoveryStatus
            | Self::RouteRecoveryStatus(_)
            | Self::TurnTokenUpdate(_)
            | Self::TurnPhaseUpdate(_) => Some(1),
            Self::SemanticNotice(notice) | Self::ErrorText(notice) | Self::FullDetailRecord(notice) => {
                Some(notice.topic.len().saturating_add(notice.body.len()))
            }
            Self::CommandOutput(chunk) => Some(
                chunk
                    .text
                    .len()
                    .saturating_add(chunk.lifecycle_id.as_ref().map_or(0, |id| id.call.as_str().len())),
            ),
            Self::ToolLifecycle(lifecycle) => Some(tool_lifecycle_byte_cost(lifecycle)),
            Self::DiffBlock(payload) => Some(payload.preview.len().saturating_add(payload.full.as_ref().map_or(
                0,
                |full| {
                    full.content()
                        .len()
                        .saturating_add(full.lifecycle_id().call.as_str().len())
                },
            ))),
            Self::BeginPrompt(_)
            | Self::BeginPromptWithSkillBindings(_)
            | Self::ContextCompaction(_)
            | Self::PrepareFreshPrompt(_)
            | Self::FinishPrompt(_)
            | Self::Notification(_)
            | Self::QuestionRequested
            | Self::OpenModelPicker
            | Self::SessionGrant(_) => None,
        }
    }
}

fn tool_lifecycle_byte_cost(event: &ToolLifecycleEvent) -> usize {
    match event {
        ToolLifecycleEvent::Provisional(tool) => tool
            .id
            .call
            .as_str()
            .len()
            .saturating_add(tool.tool_name.as_ref().map_or(0, |name| name.as_str().len())),
        ToolLifecycleEvent::AuthoritativeStarted(tool) => tool
            .id
            .call
            .as_str()
            .len()
            .saturating_add(tool.tool_name.as_str().len())
            .saturating_add(tool.reconciles.as_ref().map_or(0, |id| id.as_str().len()))
            .saturating_add(tool.arguments_json.as_ref().map_or(0, String::len)),
        ToolLifecycleEvent::Progress { id, text } => id.call.as_str().len().saturating_add(text.len()),
        ToolLifecycleEvent::Terminal(tool) => tool
            .id
            .call
            .as_str()
            .len()
            .saturating_add(tool.outcome.summary.len())
            .saturating_add(tool.result.as_ref().map_or(0, String::len))
            .saturating_add(tool.command_artifact_handle.as_ref().map_or(0, String::len)),
        ToolLifecycleEvent::TurnFinished(_) => 1,
    }
}

/// Who is responsible for finishing a slot that has stopped.
///
/// A slot that has stopped is finished exactly once. Whoever is going to finish
/// it writes itself here first, and everybody else leaves a slot carrying a
/// claim alone.
///
/// All three states are carried even though only a test writes two of them today. A cooperative
/// owner has no mutex, so on the tree as it stands there is no window to hold the slot across.
/// That is an argument for dropping the state, not yet a reason: `slotMain` is the declaration
/// that would settle whether anything real writes it and `slotMain` is unported. A state proved
/// unreachable against a partial tree has been proved less than it looks. Revisit when
/// `slotMain` lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SlotFinalizer {
    /// Nobody has claimed it, so the reaper pass may take it.
    #[default]
    Unclaimed,
    /// A caller waiting on this child claimed it.
    Caller,
    /// The reaper pass claimed it.
    Reaper,
}

/// The part of a slot the running turn reaches through a shared reference.
#[derive(Debug, Default)]
struct SlotLive {
    finished: bool,
    presentation: LivePresentationState<WorkerEvent>,
}

/// One child of this session that is running right now.
///
/// The thread handle has nothing to hold, since the run is a future the owner polls rather than
/// a thread it joins. The pointer to the worker running on that thread lands with the run loop
/// that has one.
#[derive(Debug)]
pub struct Slot {
    /// The child this slot runs.
    pub child_id: SessionId,
    /// Whether this run is picking up work an earlier run was interrupted in
    /// the middle of.
    pub retry_interrupted: bool,
    /// What the run came to, once it has come to anything.
    pub result: ChildResult,
    /// Who has claimed the finished slot, if anyone.
    pub finalizer: SlotFinalizer,
    /// Whether somebody asked for another pass after this one.
    pub wake_requested: bool,
    /// Whether the last attempt to put this slot back to work failed to start.
    pub restart_failed: bool,
    /// Whether the run in progress has been asked to stop. The slot survives
    /// it and can be put back to work, which is what separates this from
    /// [`Slot::shutdown`].
    pub cancel: bool,
    /// Whether the slot has been asked to stop for good rather than go round
    /// again.
    pub shutdown: bool,
    live: RefCell<SlotLive>,
}

impl Slot {
    /// A slot for one child, with nothing run in it yet.
    #[must_use]
    pub fn new(child_id: SessionId, retry_interrupted: bool) -> Self {
        Self {
            child_id,
            retry_interrupted,
            result: ChildResult::NoWork,
            finalizer: SlotFinalizer::Unclaimed,
            wake_requested: false,
            restart_failed: false,
            cancel: false,
            shutdown: false,
            live: RefCell::new(SlotLive::default()),
        }
    }

    /// Whether the run in this slot has stopped.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.live.borrow().finished
    }

    /// Records that the run has stopped, so nothing further is presented for
    /// it.
    pub fn mark_finished(&self) {
        self.live.borrow_mut().finished = true;
    }

    /// Records that the slot is running again, so what the new turn says is
    /// presented.
    ///
    /// This clears the finished flag and NOTHING else. Rebuilding the slot instead of clearing
    /// the flag would discard what the last turn said, which is a visible difference on every
    /// restart.
    pub fn mark_running(&self) {
        self.live.borrow_mut().finished = false;
    }

    /// Starts a fresh live presentation for one piece of work, discarding
    /// whatever the slot was still holding.
    ///
    /// Deliberately not guarded by the finished flag, which the three
    /// [`LivePresentationSink`] methods are. Those guard because they are
    /// driven by a turn that may still be talking after the slot was finished;
    /// this one is driven by the run loop opening the turn, which is the moment
    /// the flag stops being true. Guarding it would mean a restarted slot ran
    /// with the previous turn's presentation still attached.
    pub fn begin_live(&self, work_id: &WorkId) {
        self.live.borrow_mut().presentation.begin(work_id);
    }

    /// Discards the live presentation, because the turn producing it is over.
    pub fn clear_live(&self) {
        self.live.borrow_mut().presentation.clear();
    }

    /// What the running turn has said so far, or [`None`] when it has said
    /// nothing this presentation would draw.
    #[must_use]
    pub fn live_presentation(&self) -> Option<LivePresentation<WorkerEvent>> {
        self.live.borrow().presentation.snapshot()
    }
}

impl LivePresentationSink<WorkerEvent> for Slot {
    fn append_text(&self, text: &str) {
        let mut live = self.live.borrow_mut();
        if live.finished {
            return;
        }
        live.presentation.append_text(text);
        live.presentation
            .append_event(&WorkerEvent::AssistantPresentation(Box::new(
                trogonai_harness_text::markdown_stream::Event::Text(text.to_owned()),
            )));
    }

    fn append_tool(&self, tool_name: &ToolName, phase: ToolActivityPhase) {
        let mut live = self.live.borrow_mut();
        if !live.finished {
            live.presentation.append_tool(tool_name, phase);
        }
    }

    fn append_event(&self, event: &WorkerEvent) {
        let mut live = self.live.borrow_mut();
        if !live.finished {
            live.presentation.append_event(event);
        }
    }
}

impl Owner<'_> {
    /// Whether a slot whose run has stopped should be put straight back to
    /// work instead of being taken down.
    ///
    /// There is no mutex here, so the suffix is gone and the receiver says what it said:
    /// reaching an owner at all is the exclusion.
    #[must_use]
    pub fn should_restart(&self, slot: &Slot) -> bool {
        slot.wake_requested && !self.closed && !slot.shutdown
    }

    /// The slot running this child's turns here, when this owner is running
    /// one of them.
    #[must_use]
    pub fn find_slot(&self, child_id: &SessionId) -> Option<&Slot> {
        self.slots.iter().find(|slot| slot.child_id == *child_id)
    }

    /// Forgets one child's slot and hands it back, so nothing here still
    /// claims to be running the child.
    pub fn remove_slot(&mut self, child_id: &SessionId) -> Option<Slot> {
        let index = self.slots.iter().position(|slot| slot.child_id == *child_id)?;
        Some(self.slots.swap_remove(index))
    }

    /// Whether this process is the one running the child's turns, rather than
    /// some other writer holding the child's session.
    #[must_use]
    pub fn has_local_execution(&self, child_id: &SessionId) -> bool {
        self.find_slot(child_id).is_some()
    }
}

/// There is no mutex here and the shared receiver is the exclusion, so each answers from state
/// the owner already holds.
impl LiveChildOwner<WorkerEvent> for Owner<'_> {
    fn external_busy(&self, child_id: &SessionId) -> bool {
        self.find_slot(child_id)
            .is_some_and(|slot| slot.is_finished() && slot.result == ChildResult::ExternalBusy)
            || self
                .completions
                .iter()
                .any(|(id, result)| result == ChildResult::ExternalBusy && id == child_id)
            || self.recovery_external_busy.contains(child_id)
    }

    fn live_presentation(&self, child_id: &SessionId) -> Option<LivePresentation<WorkerEvent>> {
        let slot = self.find_slot(child_id)?;
        if slot.is_finished() {
            return None;
        }
        slot.live_presentation()
    }
}

#[cfg(test)]
mod tests;
