//! What running a turn, starting a child, joining one, reconciling the control
//! record, or a restart's recovery pass came to.
//!
//! Three of these are graded results rather than errors, and the grading is the
//! point. [`RunOutcome`] is only the ways a turn can stop having done its job,
//! because a turn that failed outright never returns one. [`ChildResult`] is
//! the widest of the three: it is what a caller who waited on a child is told,
//! so it has to carry every way the run ended, including the ones that never
//! reached the model.

/// What one turn came to when the service that ran it returned.
///
/// There is no failed variant. A turn that could not run at all is a service
/// error instead, and a turn that ran but committed nothing is graded as a
/// failure by the caller rather than reported as one here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunOutcome {
    /// The turn ran to the end of its work.
    Completed,
    /// The turn stopped to have a permission answered.
    AwaitingApproval,
    /// The turn stopped for a reason recovery may resume from.
    Paused,
}

/// Whether asking for a child to run put one to work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartResult {
    /// Nothing was running for this child, so a worker was given it.
    Started,
    /// A worker already had this child, and was woken rather than doubled.
    AlreadyRunning,
}

/// What a caller who waited on a child is told the run came to.
///
/// The first six say the child's own work reached a conclusion. The rest say
/// the run stopped before or around it: something outside the runtime held the session,
/// the store would not answer, the turn was never admitted, or the owner was
/// asked to shut down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChildResult {
    /// The queue ran dry with nothing left to do.
    Idle,
    /// A one-off child finished the single turn it was made for.
    Completed,
    /// The turn ended without committing a result.
    Failed,
    /// A durable cancellation landed before the turn's result did.
    Cancelled,
    /// The turn stopped to have a permission answered.
    AwaitingApproval,
    /// The turn stopped for a reason recovery may resume from.
    Paused,
    /// Something outside this owner already held the child's session.
    ExternalBusy,
    /// Nothing in the queue was runnable, and the child is not one that
    /// finishes.
    NoWork,
    /// The child's session could not be taken up for writing.
    SessionFailed,
    /// The control record could not be read, locked or written.
    ControlFailed,
    /// The turn was refused admission, or what came back did not match what
    /// was asked for.
    AdmissionFailed,
    /// The owner was asked to shut down while the turn was in flight.
    OwnerStopped,
}

/// Why joining a running child failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum JoinError {
    /// The child named is not the one running.
    #[error("that child is not the one running")]
    ChildNotActive,
    /// Another join for this child is already in flight.
    #[error("a join for this child is already in flight")]
    JoinInProgress,
}

/// How many children a restart's recovery pass touched, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecoveryReport {
    /// How many children had their control record changed.
    pub sessions_changed: usize,
    /// How many pieces of work were interrupted across those children.
    pub work_interrupted: usize,
    /// How many pieces of work were promoted to completed across those children.
    pub work_completed: usize,
    /// How many children could not be reconciled because something else was
    /// already using their control record.
    pub sessions_external_busy: usize,
    /// How many children could not be reconciled because reconciling one
    /// itself failed.
    pub sessions_failed: usize,
}

impl RecoveryReport {
    /// Whether every child the pass looked at was reconciled cleanly.
    #[must_use]
    pub fn fully_reconciled(&self) -> bool {
        self.sessions_external_busy == 0 && self.sessions_failed == 0
    }
}

/// Why a restart's recovery pass could not run at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RecoveryError {
    /// The session store recovery walks was not available.
    #[error("the session store was not available")]
    SessionStoreUnavailable,
}

/// How one pass of the notification poller's clock came to, across every
/// child it looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NotificationPollReport {
    /// How many pieces of work are registered with the poller.
    pub registered: usize,
    /// How many of those were due for a report this pass.
    pub due: usize,
    /// How many reports actually went out.
    pub emitted: usize,
    /// How many registrations the pass stopped.
    pub stopped: usize,
    /// How many reports failed in a way worth retrying.
    pub retryable_failures: usize,
}

#[cfg(test)]
mod tests;
