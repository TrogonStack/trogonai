//! What the turn loop looks like to whoever is watching it.

use trogonai_harness_permissions::PermissionRequest;
use trogonai_harness_text::FileReview;
use trogonai_harness_types::TurnId;
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;
use trogonai_harness_types::question::QuestionBatchEntry;

use crate::prompt_queue::QueueReviewReason;

/// A permission question the loop is waiting on, and the change it is about.
///
/// One value cannot disagree with itself, and the id is the question's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPermissionReview<'review> {
    /// What is being asked.
    pub request: PermissionRequest,
    /// The change being asked about, when the question is about a file.
    pub review: Option<&'review FileReview<'review>>,
}

impl<'review> PendingPermissionReview<'review> {
    /// A question about something other than a file.
    #[must_use]
    pub const fn new(request: PermissionRequest) -> Self {
        Self { request, review: None }
    }

    /// The same question, about this change.
    #[must_use]
    pub const fn about(mut self, review: &'review FileReview<'review>) -> Self {
        self.review = Some(review);
        self
    }

    /// The number the answer has to name to be an answer to this question.
    #[must_use]
    pub const fn request_id(&self) -> u64 {
        self.request.id()
    }
}

/// What the turn loop is doing, at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateSnapshot<'review> {
    /// Whether a turn is running.
    pub processing: bool,
    /// The turn that is running, when one is.
    pub active_turn_id: Option<TurnId>,
    /// How many prompts are waiting behind it.
    pub queued_count: usize,
    /// How many events are waiting to be drawn.
    pub pending_event_count: usize,
    /// Why the queue is being held, when it is.
    pub queue_review_reason: Option<QueueReviewReason>,
    /// Whether somebody has asked the turn to stop.
    pub cancel_requested: bool,
    /// Whether the stop should continue the turn with steering rather than interrupt it.
    pub cancel_continues_turn: bool,
    /// The permission question the loop is blocked on, when it is blocked.
    pub pending_permission: Option<PendingPermissionReview<'review>>,
}

/// A turn that could not be finished off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinalizationFailure {
    /// The turn.
    pub turn_id: TurnId,
    /// How far it got.
    pub outcome: TurnPresentationOutcome,
}

/// Whether the loop will still take what a person does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractiveAdmissionSnapshot {
    /// It will.
    Open,
    /// It will not: somebody asked it to stop.
    Stopped,
    /// It will not: a turn could not be finished off, and that has to be said
    /// before anything else happens.
    FinalizationFailed(FinalizationFailure),
}

/// What became of a submitted permission decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionSubmissionResult {
    /// It answered the question that was being asked.
    Accepted,
    /// It answered a question that had already been answered or withdrawn.
    Stale,
    /// Nothing was being asked.
    NoPending,
}

impl PermissionSubmissionResult {
    /// The word this outcome is traced under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Stale => "stale",
            Self::NoPending => "no_pending",
        }
    }
}

/// Why a person is being asked a question.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum QuestionPromptSource {
    /// The model asked it.
    #[default]
    AgentQuestion,
    /// A route stopped working and the runtime needs to know how to go on.
    RouteRecovery,
    /// An MCP server asked it.
    McpElicitation,
}

/// The questions a person is being asked, and who is asking.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingQuestionBatchSnapshot {
    /// What is being asked.
    pub entries: Vec<QuestionBatchEntry>,
    /// Who is asking.
    pub source: QuestionPromptSource,
}

impl PendingQuestionBatchSnapshot {
    /// A batch the model asked.
    #[must_use]
    pub fn new(entries: Vec<QuestionBatchEntry>) -> Self {
        Self {
            entries,
            source: QuestionPromptSource::AgentQuestion,
        }
    }

    /// The same batch, asked by somebody else.
    #[must_use]
    pub fn asked_by(mut self, source: QuestionPromptSource) -> Self {
        self.source = source;
        self
    }
}

/// What a person has done about the questions they were asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionResponse {
    /// Nothing yet.
    Pending,
    /// They declined to answer.
    Cancelled,
    /// One answer per question, in the order they were asked.
    Answered(Vec<String>),
}

#[cfg(test)]
mod tests;
