//! When a host is allowed to reconcile after a restart, and what it is left as.
//!
//! Two asymmetries carry the intent. An automatic trigger never waits and never
//! starts, because nothing is blocked on it; the most it does is schedule the
//! first pass. An explicit trigger waits, because somebody asked for an answer
//! and a pass already running is about to produce one. And a pass that did not
//! fully reconcile leaves the host [`RecoveryState::Deferred`] rather than
//! [`RecoveryState::Complete`], which is what makes a later explicit trigger
//! start a second pass while a later automatic one still does nothing.

/// Where a host has got to in reconciling the tree after a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RecoveryState {
    /// Nothing has been attempted, and the next trigger decides what happens.
    #[default]
    Pending,
    /// A pass has been admitted and is about to begin.
    Scheduled,
    /// A pass is under way.
    Running,
    /// A pass ran and left something unreconciled, so another one may run.
    Deferred,
    /// A pass reconciled everything, and no further pass is warranted.
    Complete,
}

impl RecoveryState {
    /// The name this state is traced under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Scheduled => "scheduled",
            Self::Running => "running",
            Self::Deferred => "deferred",
            Self::Complete => "complete",
        }
    }
}

/// Who is asking for a reconciliation pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecoveryTrigger {
    /// The host itself, on the way up, with nobody waiting on the answer.
    Automatic,
    /// An operation that cannot be answered until reconciliation has happened.
    Explicit,
}

/// What a caller asking to reconcile should do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecoveryStartDecision {
    /// Admit a pass to be run in the background, and do not wait for it.
    Schedule,
    /// Run the pass on this caller's thread.
    Start,
    /// A pass is already producing the answer this caller needs; wait for it.
    Wait,
    /// There is nothing worth doing.
    NoEffect,
}

/// How a reconciliation pass ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecoveryFinishOutcome {
    /// Every child the pass looked at was reconciled.
    FullyReconciled,
    /// The pass ran, but something was left unreconciled.
    Incomplete,
    /// The pass could not run to the end.
    Failed,
}

/// What a trigger arriving at a host in this state should do.
#[must_use]
pub const fn decide_recovery_start(state: RecoveryState, trigger: RecoveryTrigger) -> RecoveryStartDecision {
    match state {
        RecoveryState::Pending => match trigger {
            RecoveryTrigger::Automatic => RecoveryStartDecision::Schedule,
            RecoveryTrigger::Explicit => RecoveryStartDecision::Start,
        },
        RecoveryState::Scheduled | RecoveryState::Running => match trigger {
            RecoveryTrigger::Automatic => RecoveryStartDecision::NoEffect,
            RecoveryTrigger::Explicit => RecoveryStartDecision::Wait,
        },
        RecoveryState::Deferred => match trigger {
            RecoveryTrigger::Automatic => RecoveryStartDecision::NoEffect,
            RecoveryTrigger::Explicit => RecoveryStartDecision::Start,
        },
        RecoveryState::Complete => RecoveryStartDecision::NoEffect,
    }
}

/// The state a host is left in by a pass that ended this way.
#[must_use]
pub const fn recovery_state_after_finish(outcome: RecoveryFinishOutcome) -> RecoveryState {
    match outcome {
        RecoveryFinishOutcome::FullyReconciled => RecoveryState::Complete,
        RecoveryFinishOutcome::Incomplete | RecoveryFinishOutcome::Failed => RecoveryState::Deferred,
    }
}

#[cfg(test)]
mod tests;
