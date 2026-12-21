//! What is asked for when a turn is captured, and why committing one can fail.

use thiserror::Error;
use trogonai_harness_types::{SessionId, WorkId};

use crate::configuration::Configuration;
use crate::execution::preferences::TurnPreferences;

/// What is asked for when a child's next turn is captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureRequest {
    /// The child whose turn this is.
    pub child_id: SessionId,
    /// The session that owns this child.
    pub parent_id: SessionId,
    /// The session that queued the message this turn answers.
    pub source_id: SessionId,
    /// The child's own configuration at the time of capture.
    pub configuration: Configuration,
    /// What the turn actually runs with, once the child's configuration and
    /// the session's durable defaults are resolved.
    pub preferences: TurnPreferences,
}

/// Why a turn's result could not be committed to the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Error)]
pub enum CommitError {
    /// The work item named does not match anything in the queue.
    #[error("that work item is not in the queue")]
    InvalidWorkId,
    /// This turn already committed a result.
    #[error("this turn already committed a result")]
    TurnAlreadyCommitted,
    /// The session could not be written to.
    #[error("the session could not be committed to")]
    SessionCommitFailed,
}

/// What to do with a stored recovery checkpoint before active work resumes.
///
/// Committing the prior interrupted turn and cloning the checkpoint belong to `TurnContext` in
/// `trogonai-harness-agent`; this is only the decision those steps follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveRecoveryCheckpointDecision {
    /// No checkpoint is stored, or the prior work was flushed and none remains.
    None,
    /// Resume from the stored checkpoint.
    Resume,
    /// Commit the checkpoint's interrupted turn under its work id, then run
    /// without a checkpoint.
    FlushPriorWork,
}

/// Decides how one open turn should treat a stored recovery checkpoint.
///
/// # Errors
///
/// Returns [`CommitError::InvalidWorkId`] when a turn is open but either the
/// checkpoint or the active work item lacks a work id.
pub fn active_recovery_checkpoint_decision(
    has_checkpoint: bool,
    turn_open: bool,
    checkpoint_work_id: Option<&WorkId>,
    active_work_id: Option<&WorkId>,
) -> Result<ActiveRecoveryCheckpointDecision, CommitError> {
    if !has_checkpoint {
        return Ok(ActiveRecoveryCheckpointDecision::None);
    }
    if !turn_open {
        return Ok(ActiveRecoveryCheckpointDecision::Resume);
    }
    let prior_work_id = checkpoint_work_id.ok_or(CommitError::InvalidWorkId)?;
    let active_work_id = active_work_id.ok_or(CommitError::InvalidWorkId)?;
    if prior_work_id.as_str() == active_work_id.as_str() {
        Ok(ActiveRecoveryCheckpointDecision::Resume)
    } else {
        Ok(ActiveRecoveryCheckpointDecision::FlushPriorWork)
    }
}

#[cfg(test)]
mod tests;
