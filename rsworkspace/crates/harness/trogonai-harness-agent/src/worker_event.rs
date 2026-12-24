//! What the turn loop tells whoever is drawing it.

use trogonai_harness_background::notification::Notification;
use trogonai_harness_contracts::permission::SessionGrant;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_text::markdown_stream::Event as PresentationEvent;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, FinishedPrompt, HistoryTurn,
};
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::lifecycle_id::ToolLifecycleId;
use trogonai_harness_types::notice::SemanticNotice;
use trogonai_harness_types::recovery::RouteRecoveryStatus;
use trogonai_harness_types::{TurnId, TurnPhaseUpdate, TurnTokens, UserTurn};

use crate::prompt_queue::{BeginPromptWithSkillBindings, CommandOutputChunk};

/// A compaction result waiting to be committed through history publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCompaction {
    /// The turn waiting on publication.
    pub turn_id: TurnId,
    /// The summary that replaces the compacted prefix.
    pub summary: CompactedSummaryHistoryTurn,
    /// The assistant prefix still in flight, when one exists.
    pub active_prefix: Option<AssistantHistoryTurn>,
    /// Where the retained history begins, when compaction named a cut.
    pub retained_from: Option<ContextHistoryCut>,
    /// How many turns the queued snapshot may keep.
    pub max_history_turns: usize,
}

/// What a fresh prompt preparation asks the session for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshPromptPreparation {
    /// The turn waiting on publication.
    pub turn_id: TurnId,
    /// What the person submitted.
    pub user: UserTurn,
    /// The turn that finished just before this prompt, when there was one.
    pub prior_turn: Option<HistoryTurn>,
}

/// The history snapshot a fresh prompt receives after publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshPromptHistory {
    /// The conversation the prompt inherits.
    pub history: Vec<HistoryTurn>,
    /// The images the prompt may name.
    pub authorized_image_catalog: Vec<trogonai_harness_types::chat::ImageAttachment>,
    /// What the person actually asked for.
    pub root_user_intent_context: String,
    /// How much leading history lacks corrected result provenance.
    pub unversioned_history_count: usize,
}

/// One thing that happened, on its way out of the turn loop.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum WorkerEvent {
    /// Begin a turn on what the person submitted.
    BeginPrompt(Box<UserTurn>),
    /// Begin a turn that brings skills with it.
    BeginPromptWithSkillBindings(Box<BeginPromptWithSkillBindings>),
    /// Add this to what the model is told, without starting a turn.
    AppendUserFeedback(String),
    /// A piece of the model's answer, already rendered.
    AssistantPresentation(Box<PresentationEvent>),
    /// Interrupt the person.
    Notification(Notification),
    /// The model wants an answer to something.
    QuestionRequested,
    /// Let the person choose a model.
    OpenModelPicker,
    /// Something worth saying beside the conversation.
    SemanticNotice(Box<SemanticNotice>),
    /// A full-only detail record for the ctrl+o transcript.
    FullDetailRecord(Box<SemanticNotice>),
    /// A route stopped working, and this is where recovery has got to.
    RouteRecoveryStatus(Box<RouteRecoveryStatus>),
    /// Recovery is over, so stop saying where it got to.
    ClearRouteRecoveryStatus,
    /// What the provider is doing, in the words a person reads while waiting.
    ApiStatusText(String),
    /// Output a running command produced.
    CommandOutput(CommandOutputChunk),
    /// A running command produced its last output.
    CommandOutputComplete(Option<ToolLifecycleId>),
    /// A tool call reached the next point in its life.
    ToolLifecycle(Box<ToolLifecycleEvent>),
    /// The turn has spent this much.
    TurnTokenUpdate(TurnTokens),
    /// The turn moved on to a different kind of work.
    TurnPhaseUpdate(TurnPhaseUpdate),
    /// A change to a file, drawn as a diff.
    DiffBlock(Box<DiffEntryPayload>),
    /// A context compaction result waiting to be committed.
    ContextCompaction(ContextCompaction),
    /// A fresh prompt needs a history snapshot before it can begin.
    PrepareFreshPrompt(FreshPromptPreparation),
    /// The turn is over, and this is what it came to.
    FinishPrompt(Box<FinishedPrompt>),
    /// A permission the session now holds.
    SessionGrant(Box<SessionGrant>),
    /// Something went wrong, said in the words a person reads.
    ErrorText(Box<SemanticNotice>),
    /// A turn that can never recover hands the prompt back to the composer.
    RestoreFailedPrompt(String),
}

/// Everything the loop had to say, and whether it was asked to stop.
///
/// The stop flag travels with the events rather than being asked for
/// separately, because a surface that drained the events and then asked would
/// draw a turn as still running after it had been cancelled.
#[derive(Debug, Clone, Default)]
pub struct WorkerEventBatch {
    /// What happened, in the order it happened.
    pub events: Vec<WorkerEvent>,
    /// Whether somebody asked the turn to stop.
    pub cancel_requested: bool,
}

impl WorkerEventBatch {
    /// A batch of events from a turn nobody has stopped.
    #[must_use]
    pub const fn new(events: Vec<WorkerEvent>) -> Self {
        Self {
            events,
            cancel_requested: false,
        }
    }

    /// The same batch, from a turn somebody has asked to stop.
    #[must_use]
    pub const fn cancelled(mut self) -> Self {
        self.cancel_requested = true;
        self
    }

    /// Whether there is nothing to draw and nothing to report.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.events.is_empty() && !self.cancel_requested
    }
}

#[cfg(test)]
mod tests;
