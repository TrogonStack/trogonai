//! Worker turn coordination at the interaction boundary.
//!
//! The concrete event queue lives in `trogonai-harness-agent`, which depends on this crate.
//! This module therefore owns the behavior the application surface implements,
//! while the eventual composition adapter translates concrete worker events
//! into these calls.

use std::collections::VecDeque;

use trogonai_harness_text::clipped_label;
use trogonai_harness_types::{
    FinishedPrompt, SemanticNotice, ToolLifecycleEvent, ToolLifecycleId, ToolOutcomeKind, TurnId,
    TurnPresentationOutcome, UserTurn, WebFetchProgress, WebSearchProgress,
};

use crate::runtime::Runtime;

/// How an event from an interrupted turn enters the surface reducer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelledEventAdmission {
    /// Reduce the event normally.
    Admit,
    /// Discard the event.
    Drop,
    /// Retain this event and its suffix until a lifecycle closure arrives.
    DeferUntilClosure,
}

/// The cancellation-relevant projection of one worker event.
///
/// The concrete worker event remains in `trogonai-harness-agent`; its composition adapter can
/// borrow lifecycle events into this lower-crate projection without creating a
/// dependency cycle.
#[derive(Clone, Copy, Debug)]
pub enum CancellationEvent<'a> {
    /// A plain or skill-bound prompt begins a new batch segment.
    BeginPrompt,
    /// A tool or turn lifecycle event.
    ToolLifecycle(&'a ToolLifecycleEvent),
    /// An event with no bearing on cancellation closure detection.
    Other,
}

/// Whether a detached batch contains the closure needed to admit a cancelled
/// tool start.
#[must_use]
fn batch_contains_interrupted_closure(events: &[CancellationEvent<'_>], id: &ToolLifecycleId) -> bool {
    events.iter().any(|event| {
        let CancellationEvent::ToolLifecycle(lifecycle) = event else {
            return false;
        };
        match lifecycle {
            ToolLifecycleEvent::Terminal(terminal) => {
                matches!(
                    terminal.outcome.kind,
                    ToolOutcomeKind::Cancelled | ToolOutcomeKind::Unknown
                ) && terminal.id == *id
            }
            ToolLifecycleEvent::TurnFinished(finished) => {
                finished.outcome == TurnPresentationOutcome::Interrupted && finished.turn == id.turn
            }
            ToolLifecycleEvent::Provisional(_)
            | ToolLifecycleEvent::AuthoritativeStarted(_)
            | ToolLifecycleEvent::Progress { .. } => false,
        }
    })
}

/// Whether the current prompt segment ends with an interrupted turn.
///
/// A prompt at index zero belongs to the segment being inspected. A later
/// prompt starts the next segment and fences any interrupted closure after it.
#[must_use]
pub fn batch_segment_ends_interrupted(events: &[CancellationEvent<'_>]) -> bool {
    for (index, event) in events.iter().enumerate() {
        if index > 0 && matches!(event, CancellationEvent::BeginPrompt) {
            return false;
        }
        if let CancellationEvent::ToolLifecycle(ToolLifecycleEvent::TurnFinished(finished)) = event
            && finished.outcome == TurnPresentationOutcome::Interrupted
        {
            return true;
        }
    }
    false
}

/// Classifies a cancelled tool start against its detached batch and finalized
/// lifecycle watermark.
///
/// Closure detection deliberately precedes the finalized-turn guard. A
/// detached batch may carry a start and its interrupted closure even when the
/// presenter has already advanced its watermark; admitting the complete pair
/// lets the lifecycle reducer settle it atomically.
#[must_use]
pub fn cancelled_tool_start_admission(
    finalized_turn_watermark: TurnId,
    id: &ToolLifecycleId,
    batch_events: &[CancellationEvent<'_>],
) -> CancelledEventAdmission {
    if batch_contains_interrupted_closure(batch_events, id) {
        return CancelledEventAdmission::Admit;
    }
    if id.turn <= finalized_turn_watermark {
        return CancelledEventAdmission::Drop;
    }
    CancelledEventAdmission::DeferUntilClosure
}

/// Whether pending assistant text reached its durable presentation boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssistantTextDrainResult {
    /// All pending assistant text was presented.
    Drained,
    /// Presentation cannot cross the boundary yet.
    Blocked,
}

/// An owned worker-event batch detached from its concurrent queue.
///
/// The batch keeps the most recently claimed event alongside the unvisited suffix so the
/// complete suffix can be transferred back to the queue when a presentation boundary blocks
/// reduction.
#[derive(Debug)]
pub struct DetachedWorkerEventBatch<T> {
    claimed: Option<T>,
    events: VecDeque<T>,
}

impl<T> DetachedWorkerEventBatch<T> {
    /// Takes ownership of a detached event sequence.
    #[must_use]
    pub fn init(events: Vec<T>) -> Self {
        Self {
            claimed: None,
            events: events.into(),
        }
    }

    /// Advances to the next event and borrows it for reduction.
    ///
    /// Advancing releases the preceding claimed event. The batch retains the
    /// new claim until the next advance, transfer, or drop.
    pub fn claim(&mut self) -> Option<&T> {
        self.claimed = self.events.pop_front();
        self.claimed.as_ref()
    }

    /// Iterates over the current claim followed by the unvisited suffix.
    pub fn claimed_and_remaining(&self) -> impl Iterator<Item = &T> {
        assert!(
            self.claimed.is_some(),
            "claimed_and_remaining requires a successful claim"
        );
        self.claimed.iter().chain(self.events.iter())
    }

    /// Transfers the current claim and unvisited suffix out of this batch.
    ///
    /// The returned order is identical to the original detached sequence from
    /// the current claim onward. Once transferred, dropping the batch cannot
    /// release any of those events.
    pub fn mark_claimed_and_remaining_transferred(&mut self) -> Vec<T> {
        let mut transferred = Vec::with_capacity(usize::from(self.claimed.is_some()) + self.events.len());
        if let Some(claimed) = self.claimed.take() {
            transferred.push(claimed);
        }
        transferred.extend(self.events.drain(..));
        transferred
    }
}

/// Application behavior invoked while a detached worker-event batch is reduced.
///
/// Associated payload types keep this lower crate independent of the concrete queue,
/// presentation, and permission crates while preserving each call site's ownership.
pub trait WorkerEventHandler {
    /// Error returned by an application callback.
    type Error;
    /// A skill attached to a prompt.
    type SkillBinding;
    /// A skill's source span in the submitted prompt.
    type SkillDisplaySpan;
    /// An owned Markdown table presentation.
    type Table;
    /// An owned Markdown code-block presentation.
    type CodeBlock;
    /// The stdout or stderr identity of command output.
    type CommandStream;
    /// An owned diff presentation.
    type Diff;
    /// A session permission granted by the completed turn.
    type SessionGrant;
    /// Snapshot used to classify lifecycle admission.
    type LifecycleSnapshot;
    /// Existing lifecycle presentation record.
    type LifecycleRecord;
    /// Effects produced by applying one lifecycle event.
    type LifecycleTransition;

    /// Returns the current tool-lifecycle presentation snapshot.
    fn lifecycle_snapshot(&self) -> Self::LifecycleSnapshot;

    /// Finds a visible tool-lifecycle record.
    fn lifecycle_record(&self, id: &ToolLifecycleId) -> Option<Self::LifecycleRecord>;

    /// Applies one tool-lifecycle event to the presentation.
    fn apply_tool_lifecycle(&mut self, event: ToolLifecycleEvent) -> Result<Self::LifecycleTransition, Self::Error>;

    /// Settles lifecycle bookkeeping after an event batch.
    fn finish_tool_lifecycle_batch(&mut self) -> Result<(), Self::Error>;

    /// Writes the card for a prompt beginning without skill metadata.
    fn write_user_prompt(&mut self, prompt: UserTurn) -> Result<(), Self::Error>;

    /// Writes the card for a prompt beginning with skill metadata.
    fn write_user_prompt_with_skill_bindings(
        &mut self,
        prompt: UserTurn,
        skill_bindings: &[Self::SkillBinding],
        skill_display_spans: &[Self::SkillDisplaySpan],
    ) -> Result<(), Self::Error> {
        let _ = (skill_bindings, skill_display_spans);
        self.write_user_prompt(prompt)
    }

    /// Appends assistant text.
    fn append_text(&mut self, text: &str) -> Result<(), Self::Error>;

    /// Takes ownership of a table presentation.
    fn append_table(&mut self, table: Self::Table) -> Result<(), Self::Error> {
        drop(table);
        Ok(())
    }

    /// Takes ownership of a code-block presentation.
    fn append_code_block(&mut self, block: Self::CodeBlock) -> Result<(), Self::Error> {
        drop(block);
        Ok(())
    }

    /// Appends a thematic rule.
    fn append_thematic_rule(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Flushes pending paced assistant text before a semantic boundary.
    fn drain_assistant_text(&mut self) -> Result<AssistantTextDrainResult, Self::Error>;

    /// Opens the model picker.
    fn open_model_picker(&mut self) -> Result<(), Self::Error>;

    /// Writes a semantic notice.
    fn semantic_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;

    /// Appends one command-output chunk.
    fn command_output(
        &mut self,
        lifecycle_id: Option<ToolLifecycleId>,
        stream: Self::CommandStream,
        text: &str,
    ) -> Result<(), Self::Error>;

    /// Finalizes a command-output block.
    fn command_output_complete(&mut self, lifecycle_id: Option<ToolLifecycleId>) -> Result<(), Self::Error>;

    /// Takes ownership of a diff presentation.
    fn diff_block(&mut self, diff: Self::Diff) -> Result<(), Self::Error>;

    /// Appends a completed prompt to history.
    fn append_history_turn(&mut self, prompt: FinishedPrompt) -> Result<(), Self::Error>;

    /// Records a permission granted to this session.
    fn session_grant(&mut self, grant: Self::SessionGrant) -> Result<(), Self::Error>;

    /// Writes a terminal error notice.
    fn error_text(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;
}

/// Opens the worker-requested inline model picker only when the composer is not
/// borrowed by the Ctrl+P catalog.
///
/// Returns whether the callback ran.
///
/// # Errors
///
/// Returns the callback's error.
pub fn open_worker_model_picker<E>(runtime: &Runtime, open: impl FnOnce() -> Result<(), E>) -> Result<bool, E> {
    if runtime.model_picker_draft_is_stashed() {
        return Ok(false);
    }
    open().map(|()| true)
}

/// Formats web-search progress for the worker status row.
#[must_use]
pub(crate) fn format_web_search_progress(progress: &WebSearchProgress) -> String {
    match progress {
        WebSearchProgress::QueryStarted(query) => {
            format!("● Searching\x1b[0m \x1b[38;5;245m{}\x1b[0m", clipped_label(query, 120))
        }
        WebSearchProgress::ResultsReceived { query, result_count } => {
            let suffix = if *result_count == 1 { "" } else { "s" };
            format!(
                "● Found {result_count} result{suffix}\x1b[0m \x1b[38;5;245m{}\x1b[0m",
                clipped_label(query, 120)
            )
        }
    }
}

/// Formats web-fetch progress for the worker status row.
#[must_use]
pub(crate) fn format_web_fetch_progress(progress: &WebFetchProgress) -> String {
    match progress {
        WebFetchProgress::Fetching(url) => {
            format!("● Fetching\x1b[0m \x1b[38;5;245m{}\x1b[0m", clipped_label(url, 120))
        }
        WebFetchProgress::Converting(url) => {
            format!("● Converting\x1b[0m \x1b[38;5;245m{}\x1b[0m", clipped_label(url, 120))
        }
    }
}

#[cfg(test)]
mod tests;
