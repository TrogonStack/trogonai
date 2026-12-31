use trogon_decider::Evolve;
use trogon_decider::testing::TestCase;

use super::*;
use trogonai_proto::files::imports::FileImportEventCase;

use crate::commands::tests::{abandoned, at, attempt, failed, file_import_id, requested, started, stored};
use crate::commands::{EvolveError, StateInvariantError};

fn abandon(number: u32, cause: AbandonmentCause, observed: i64) -> AbandonFileImportAttempt {
    AbandonFileImportAttempt {
        file_import_id: file_import_id(),
        attempt: attempt(number),
        observed_at: at(observed),
        cause,
    }
}

#[test]
fn started_attempt_past_its_deadline_is_abandoned() {
    TestCase::<AbandonFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a"), started(1)])
        .when(abandon(1, AbandonmentCause::DeadlinePassed, 601))
        .then([abandoned(1, AbandonmentCause::DeadlinePassed, 601)]);
}

#[test]
fn started_attempt_at_its_deadline_is_kept() {
    TestCase::<AbandonFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a"), started(1)])
        .when(abandon(1, AbandonmentCause::DeadlinePassed, 600))
        .then_error(AbandonFileImportAttemptError::DeadlineNotPassed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn deadline_cause_needs_a_started_attempt() {
    TestCase::<AbandonFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(abandon(1, AbandonmentCause::DeadlinePassed, 601))
        .then_error(AbandonFileImportAttemptError::NotStarted {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn unstarted_attempt_with_exhausted_deliveries_is_abandoned() {
    TestCase::<AbandonFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(abandon(1, AbandonmentCause::DeliveriesExhausted, 5))
        .then([abandoned(1, AbandonmentCause::DeliveriesExhausted, 5)]);
}

#[test]
fn exhausted_deliveries_leave_a_started_attempt_to_its_deadline() {
    TestCase::<AbandonFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a"), started(1)])
        .when(abandon(1, AbandonmentCause::DeliveriesExhausted, 5))
        .then_error(AbandonFileImportAttemptError::AlreadyStarted {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn repeated_abandonment_is_no_change() {
    TestCase::<AbandonFileImportAttempt>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            started(1),
            abandoned(1, AbandonmentCause::DeadlinePassed, 601),
        ])
        .when(abandon(1, AbandonmentCause::DeadlinePassed, 700))
        .then_error(AbandonFileImportAttemptError::NoChange {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn stored_attempt_is_never_abandoned() {
    TestCase::<AbandonFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a"), started(1), stored(1)])
        .when(abandon(1, AbandonmentCause::DeadlinePassed, 601))
        .then_error(AbandonFileImportAttemptError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn failed_attempt_is_never_abandoned() {
    TestCase::<AbandonFileImportAttempt>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            started(1),
            failed(1, FetchFailureReason::NotFound),
        ])
        .when(abandon(1, AbandonmentCause::DeadlinePassed, 601))
        .then_error(AbandonFileImportAttemptError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn unknown_attempt_is_refused() {
    TestCase::<AbandonFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(abandon(2, AbandonmentCause::DeliveriesExhausted, 5))
        .then_error(AbandonFileImportAttemptError::UnknownAttempt {
            file_import_id: file_import_id(),
            attempt: attempt(2),
        });
}

#[test]
fn replay_rejects_an_unreadable_deadline_when_the_attempt_starts() {
    let mut start = started(1);
    if let Some(FileImportEventCase::FileImportAttemptStarted(started)) = &mut start.event {
        started.attempt_deadline.get_or_insert_default().seconds = i64::MAX;
    }
    let state = FileImportState::default()
        .evolve(&requested("board:thread-1", "connection-a"))
        .unwrap();
    assert_eq!(
        state.evolve(&start),
        Err(EvolveError::Invariant(StateInvariantError::UnreadableDeadline {
            attempt: 1
        }))
    );
}
