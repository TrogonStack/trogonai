use trogon_decider::testing::TestCase;

use chrono::{DateTime, Utc};

use super::*;
use crate::commands::domain::{AbandonmentCause, DeliveryBudgetError, FetchFailureReason};
use crate::commands::tests::{
    abandoned, at, attempt, budget, failed, file_import_id, requested, retried, started, stored,
};

fn start(number: u32) -> StartFileImportAttempt {
    StartFileImportAttempt {
        file_import_id: file_import_id(),
        attempt: attempt(number),
        started_at: at(0),
        delivery_budget: budget(),
    }
}

#[test]
fn starting_the_open_attempt_records_its_deadline() {
    TestCase::<StartFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(start(1))
        .then([started(1)]);
}

#[test]
fn redelivered_start_is_no_change() {
    TestCase::<StartFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a"), started(1)])
        .when(start(1))
        .then_error(StartFileImportAttemptError::NoChange {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn closed_attempt_cannot_start() {
    TestCase::<StartFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a"), stored(1)])
        .when(start(1))
        .then_error(StartFileImportAttemptError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn stale_attempt_cannot_start_after_a_retry() {
    TestCase::<StartFileImportAttempt>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
            retried("board:thread-1", 2),
        ])
        .when(start(1))
        .then_error(StartFileImportAttemptError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn unknown_attempt_is_refused() {
    TestCase::<StartFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(start(2))
        .then_error(StartFileImportAttemptError::UnknownAttempt {
            file_import_id: file_import_id(),
            attempt: attempt(2),
        });
}

#[test]
fn unrequested_import_has_no_attempt() {
    TestCase::<StartFileImportAttempt>::new()
        .given_no_history()
        .when(start(1))
        .then_error(StartFileImportAttemptError::UnknownAttempt {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn attempt_abandoned_before_it_started_cannot_start() {
    TestCase::<StartFileImportAttempt>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            abandoned(1, AbandonmentCause::DeliveriesExhausted, 5),
        ])
        .when(start(1))
        .then_error(StartFileImportAttemptError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn deadline_past_the_end_of_time_is_refused() {
    let mut command = start(1);
    command.started_at = DateTime::<Utc>::MAX_UTC;
    TestCase::<StartFileImportAttempt>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(command)
        .then_error(StartFileImportAttemptError::Deadline(DeliveryBudgetError::Overflow));
}
