//! What a child has been asked to do and has not finished doing.

use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_types::{SessionId, time::UnixMillis};

use crate::name::OperationId;
use crate::text::{CancellationReason, RootUserEvidence};

/// Where one queued turn has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum QueueStatus {
    /// Waiting for the child to get to it.
    #[default]
    Pending,
    /// The child is working on it.
    Running,
    /// The child stopped to have something approved.
    AwaitingApproval,
    /// The child finished it.
    Completed,
    /// Something went wrong.
    Failed,
    /// Somebody said to stop.
    Cancelled,
    /// It stopped without finishing and without anybody saying so.
    Interrupted,
}

impl QueueStatus {
    /// The spelling this status is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

/// One thing a child was asked to do.
///
/// The evidence carries what the person at the top of the tree actually said,
/// so a child several levels down answers the request that was made rather than
/// somebody's paraphrase of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedMessage {
    /// What this queued turn is called. The manager issues it.
    pub id: OperationId,
    /// Which session asked for it.
    pub source_id: SessionId,
    /// What was said.
    pub content: String,
    /// What the person at the top of the tree was working towards.
    pub root_user_intent_context: Option<RootUserContext>,
    /// What that person actually said, in their own words.
    pub root_user_evidence: Option<RootUserEvidence>,
    /// Where this turn has got to.
    pub status: QueueStatus,
    /// Why it was stopped, when somebody stopped it.
    pub cancellation_reason: Option<CancellationReason>,
    /// When it was queued.
    pub created_at_ms: UnixMillis,
}

impl QueuedMessage {
    /// A turn that has been queued and nothing else.
    #[must_use]
    pub fn new(id: OperationId, source_id: SessionId, content: impl Into<String>, created_at_ms: UnixMillis) -> Self {
        Self {
            id,
            source_id,
            content: content.into(),
            root_user_intent_context: None,
            root_user_evidence: None,
            status: QueueStatus::Pending,
            cancellation_reason: None,
            created_at_ms,
        }
    }
}

#[cfg(test)]
mod tests;
