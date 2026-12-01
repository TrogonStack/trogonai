//! What the turn does about an attempt that produced no turn at all.

use trogonai_harness_types::ModelRecoveryRequiredAction;

use crate::checkpoint::paused_required_action;
use crate::gateway_step::AttemptRecovery;
use crate::recovery::{Decision, Strategy, ToolEvidence};

/// What the turn knows once a failed attempt has been accounted for.
#[derive(Debug, Clone, Copy)]
pub struct FailedAttemptInput {
    /// What the policy decided about the failure.
    pub recovery: AttemptRecovery,
    /// What is known about a tool the failed attempt had asked for.
    pub tool: ToolEvidence,
    /// Whether a person has asked the turn to hold rather than stop.
    pub pause_requested: bool,
    /// Whether a person has asked the turn to stop.
    pub cancelled: bool,
    /// Whether the wait before the next attempt ran to its end.
    ///
    /// An attempt that is not retrying has nothing to wait for, and so has
    /// always waited long enough.
    pub delay_completed: bool,
}

/// The move the turn makes after an attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedAttemptNext {
    /// The turn holds where it is, and a person is told what to do about it.
    Paused(ModelRecoveryRequiredAction),
    /// The person stopped the turn.
    Interrupted,
    /// The turn spends another of the requests it was allowed.
    Retry,
    /// The turn is over, and the failure is what a person is left with.
    Terminal,
}

/// Settles what the turn does about a failed attempt.
///
/// A person who asked the turn to hold is answered before one who let it retry,
/// because holding is what they asked for and a retry would ignore it. A stop
/// is answered next, and an interrupted wait counts as a stop: the wait only
/// ends early because the person ended it.
///
/// There is one reading here.
#[must_use]
pub fn failed_attempt_next(input: FailedAttemptInput) -> FailedAttemptNext {
    if input.pause_requested {
        return FailedAttemptNext::Paused(paused_required_action(input.tool));
    }
    if input.cancelled || !input.delay_completed {
        return FailedAttemptNext::Interrupted;
    }
    if input.recovery.decision().required_action == crate::recovery::RequiredAction::SurfaceStall {
        return FailedAttemptNext::Terminal;
    }
    if input.recovery.auto_recovers() {
        return FailedAttemptNext::Retry;
    }
    if input.recovery.decision().strategy == Strategy::Pause {
        return FailedAttemptNext::Paused(input.recovery.decision().required_action.into());
    }
    FailedAttemptNext::Terminal
}

/// What the turn knows once a policy has weighed an attempt that arrived.
#[derive(Debug, Clone, Copy)]
pub struct RecoveredAttemptInput {
    /// The move the policy settled on.
    pub decision: Decision,
    /// Whether a person has asked the turn to stop.
    pub cancelled: bool,
    /// Whether the wait before the next attempt ran to its end.
    pub delay_completed: bool,
}

/// The move the turn makes about an attempt that reached the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveredAttemptNext {
    /// The turn holds where it is, and a person is told what to do about it.
    Paused(ModelRecoveryRequiredAction),
    /// The turn spends another of the requests it was allowed.
    Retry,
    /// The person stopped the turn.
    Interrupted,
    /// There is nothing recovery can do, and the caller carries on with what
    /// the attempt actually produced.
    CarryOn,
}

/// Settles what the turn does about an attempt the gateway answered.
///
/// They agree on everything else, including that a wait cut short is not by itself a stop: a
/// turn whose wait ended early without anyone stopping it carries on to whatever the attempt
/// produced.
#[must_use]
pub fn recovered_attempt_next(input: RecoveredAttemptInput) -> RecoveredAttemptNext {
    if input.decision.required_action == crate::recovery::RequiredAction::SurfaceStall {
        return RecoveredAttemptNext::Paused(ModelRecoveryRequiredAction::SurfaceStall);
    }
    if input.decision.strategy == Strategy::Pause {
        return RecoveredAttemptNext::Paused(input.decision.required_action.into());
    }
    if !input.decision.auto_recovers() {
        return RecoveredAttemptNext::CarryOn;
    }
    if input.delay_completed {
        return RecoveredAttemptNext::Retry;
    }
    if input.cancelled {
        return RecoveredAttemptNext::Interrupted;
    }
    RecoveredAttemptNext::CarryOn
}

#[cfg(test)]
mod tests;
