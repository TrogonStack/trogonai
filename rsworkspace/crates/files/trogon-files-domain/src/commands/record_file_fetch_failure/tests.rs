use trogon_decider::testing::TestCase;

use super::*;
use crate::commands::domain::FetchFailureReason;
use crate::commands::tests::{attempt, failed, file_import_id, requested, started, stored};

fn record(number: u32, reason: FetchFailureReason) -> RecordFileFetchFailure {
    RecordFileFetchFailure {
        file_import_id: file_import_id(),
        attempt: attempt(number),
        reason: RecordableFailureReason::new(reason).unwrap(),
        detail: None,
    }
}

#[test]
fn failure_closes_the_open_attempt() {
    TestCase::<RecordFileFetchFailure>::new()
        .given([requested("board:thread-1", "connection-a"), started(1)])
        .when(record(1, FetchFailureReason::NotFound))
        .then([failed(1, FetchFailureReason::NotFound)]);
}

#[test]
fn retryable_follows_the_reason() {
    TestCase::<RecordFileFetchFailure>::new()
        .given([requested("board:thread-1", "connection-a"), started(1)])
        .when(record(1, FetchFailureReason::ConnectionUnavailable))
        .then([failed(1, FetchFailureReason::ConnectionUnavailable)]);
    assert!(FetchFailureReason::ConnectionUnavailable.retryable_by_default());
    assert!(!FetchFailureReason::NotFound.retryable_by_default());
}

#[test]
fn redelivered_failure_is_no_change() {
    TestCase::<RecordFileFetchFailure>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            started(1),
            failed(1, FetchFailureReason::TooLarge),
        ])
        .when(record(1, FetchFailureReason::TooLarge))
        .then_error(RecordFileFetchFailureError::NoChange {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn different_failure_for_a_failed_attempt_is_refused() {
    TestCase::<RecordFileFetchFailure>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            started(1),
            failed(1, FetchFailureReason::TooLarge),
        ])
        .when(record(1, FetchFailureReason::NotFound))
        .then_error(RecordFileFetchFailureError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn failure_after_a_store_is_refused() {
    TestCase::<RecordFileFetchFailure>::new()
        .given([requested("board:thread-1", "connection-a"), started(1), stored(1)])
        .when(record(1, FetchFailureReason::NotFound))
        .then_error(RecordFileFetchFailureError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn unknown_attempt_is_refused() {
    TestCase::<RecordFileFetchFailure>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(record(3, FetchFailureReason::NotFound))
        .then_error(RecordFileFetchFailureError::UnknownAttempt {
            file_import_id: file_import_id(),
            attempt: attempt(3),
        });
}
