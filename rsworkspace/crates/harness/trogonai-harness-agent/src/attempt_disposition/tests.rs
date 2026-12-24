use std::time::{Duration, SystemTime};

use trogonai_harness_contracts::provider::{Delivery, NetworkFailureCause};
use trogonai_harness_contracts::{NetworkFailure, ProviderError};
use trogonai_harness_gateway::{NetworkCallKind, TracedNetworkCall};

use super::*;
use crate::checkpoint::StreamProgress;
use crate::gateway_step::{AttemptFailureError, AttemptRecoveryInput, FailedAttemptAccount};
use crate::recovery::{AttemptState, Delivery as RecoveryDelivery, Evidence, FailureCause, RetryPacing, decide};

fn a_transport_failure() -> AttemptFailureError {
    AttemptFailureError::Provider {
        error: ProviderError::Transport {
            message: "the connection went".to_owned(),
            failure: NetworkFailure {
                cause: NetworkFailureCause::TransportInterrupted,
                delivery: Delivery::DefinitelyUnsent,
            },
        },
        metric: Box::new(TracedNetworkCall::new(
            NetworkCallKind::Gateway,
            SystemTime::UNIX_EPOCH,
            Duration::from_millis(1),
        )),
    }
}

fn a_recovery(spent: u32, limit: u32) -> AttemptRecovery {
    let account = FailedAttemptAccount::of(
        &a_transport_failure(),
        spent as usize,
        FailureCause::TransportInterrupted,
    );
    AttemptRecovery::of(
        &account,
        AttemptRecoveryInput {
            progress: StreamProgress::default(),
            attempts: AttemptState::new(u32::try_from(account.consumed_attempts()).unwrap_or(0)).with_limit(limit),
            pacing: RetryPacing::Idle,
            tool: ToolEvidence::None,
            recovering: None,
            cancelled: false,
            exchange_progress: crate::recovery::Progress::Unknown,
            recovery_elapsed: None,
        },
    )
}

fn next(recovery: AttemptRecovery, pause: bool, cancelled: bool, waited: bool) -> FailedAttemptNext {
    failed_attempt_next(FailedAttemptInput {
        recovery,
        tool: ToolEvidence::None,
        pause_requested: pause,
        cancelled,
        delay_completed: waited,
    })
}

#[test]
fn a_turn_with_requests_left_asks_again() {
    assert_eq!(next(a_recovery(0, 4), false, false, true), FailedAttemptNext::Retry);
}

#[test]
fn a_turn_a_person_held_holds_even_though_it_could_have_retried() {
    let held = next(a_recovery(0, 4), true, false, true);
    assert_eq!(
        held,
        FailedAttemptNext::Paused(ModelRecoveryRequiredAction::ContinueLater)
    );
}

#[test]
fn a_wait_that_ended_early_ended_because_the_person_ended_it() {
    assert_eq!(
        next(a_recovery(0, 4), false, false, false),
        FailedAttemptNext::Interrupted
    );
    assert_eq!(
        next(a_recovery(0, 4), false, true, true),
        FailedAttemptNext::Interrupted
    );
}

#[test]
fn a_turn_that_has_spent_everything_still_retries_autonomously() {
    assert_eq!(next(a_recovery(3, 4), false, false, true), FailedAttemptNext::Retry);
}

fn arrived(decision: Decision, cancelled: bool, waited: bool) -> RecoveredAttemptNext {
    recovered_attempt_next(RecoveredAttemptInput {
        decision,
        cancelled,
        delay_completed: waited,
    })
}

fn a_decision(cause: FailureCause, spent: u32, limit: u32) -> Decision {
    decide(Evidence::new(
        cause,
        RecoveryDelivery::PossiblySent,
        AttemptState::new(spent).with_limit(limit),
    ))
}

#[test]
fn an_answered_attempt_with_requests_left_asks_again() {
    assert_eq!(
        arrived(a_decision(FailureCause::RateLimited, 1, 4), false, true),
        RecoveredAttemptNext::Retry
    );
}

#[test]
fn an_answered_attempt_that_spent_everything_still_retries() {
    assert_eq!(
        arrived(a_decision(FailureCause::RateLimited, 4, 4), false, true),
        RecoveredAttemptNext::Retry
    );
}

#[test]
fn a_retry_a_person_stopped_is_a_stop() {
    assert_eq!(
        arrived(a_decision(FailureCause::RateLimited, 1, 4), true, false),
        RecoveredAttemptNext::Interrupted
    );
}

#[test]
fn a_wait_cut_short_by_nobody_leaves_the_answer_to_speak_for_itself() {
    assert_eq!(
        arrived(a_decision(FailureCause::RateLimited, 1, 4), false, false),
        RecoveredAttemptNext::CarryOn
    );
}

#[test]
fn a_failure_nothing_is_known_about_ends_the_turn() {
    let account = FailedAttemptAccount::of(&AttemptFailureError::Cancelled, 0, FailureCause::TransportInterrupted);
    let recovery = AttemptRecovery::of(
        &account,
        AttemptRecoveryInput {
            progress: StreamProgress::default(),
            attempts: AttemptState::new(0).with_limit(4),
            pacing: RetryPacing::Idle,
            tool: ToolEvidence::None,
            recovering: None,
            cancelled: false,
            exchange_progress: crate::recovery::Progress::Unknown,
            recovery_elapsed: None,
        },
    );
    assert_eq!(next(recovery, false, false, true), FailedAttemptNext::Terminal);
}
