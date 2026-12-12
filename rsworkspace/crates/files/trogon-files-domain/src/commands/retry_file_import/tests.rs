use trogon_decider::Evolve;
use trogon_decider::testing::TestCase;

use super::*;
use crate::commands::domain::FetchFailureReason;
use crate::commands::tests::{
    attempt, connection, connection_changed, failed, file_import_id, requested, requester, retried, shared, started,
    stored,
};

fn retry(requester_name: &str, failed_attempt: u32, connection_id: &str) -> RetryFileImport {
    RetryFileImport {
        file_import_id: file_import_id(),
        requester: requester(requester_name),
        failed_attempt: attempt(failed_attempt),
        connection: connection(connection_id),
    }
}

fn no_change(failed_attempt: u32) -> RetryFileImportError {
    RetryFileImportError::NoChange {
        file_import_id: file_import_id(),
        failed_attempt: attempt(failed_attempt),
    }
}

#[test]
fn retry_after_the_seen_failure_opens_the_next_attempt() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
        ])
        .when(retry("board:thread-1", 1, "connection-a"))
        .then([retried("board:thread-1", 2)]);
}

#[test]
fn any_requester_in_the_set_may_retry() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            shared("board:thread-2"),
            failed(1, FetchFailureReason::IntegrityMismatch),
        ])
        .when(retry("board:thread-2", 1, "connection-a"))
        .then([retried("board:thread-2", 2)]);
}

#[test]
fn replayed_retry_is_no_change_once_the_next_attempt_is_open() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
            retried("board:thread-1", 2),
        ])
        .when(retry("board:thread-1", 1, "connection-a"))
        .then_error(no_change(1));
}

#[test]
fn replayed_retry_stays_no_change_after_the_next_attempt_fails_too() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
            retried("board:thread-1", 2),
            failed(2, FetchFailureReason::ProviderUnavailable),
        ])
        .when(retry("board:thread-1", 1, "connection-a"))
        .then_error(no_change(1));
}

#[test]
fn retry_of_the_latest_failure_opens_the_attempt_after_it() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
            retried("board:thread-1", 2),
            failed(2, FetchFailureReason::ProviderUnavailable),
        ])
        .when(retry("board:thread-1", 2, "connection-a"))
        .then([retried("board:thread-1", 3)]);
}

#[test]
fn retry_naming_a_future_attempt_is_no_change() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
        ])
        .when(retry("board:thread-1", 2, "connection-a"))
        .then_error(no_change(2));
}

#[test]
fn retry_of_an_open_attempt_is_no_change() {
    TestCase::<RetryFileImport>::new()
        .given([requested("board:thread-1", "connection-a"), started(1)])
        .when(retry("board:thread-1", 1, "connection-a"))
        .then_error(no_change(1));
}

#[test]
fn retry_of_a_stored_attempt_is_no_change() {
    TestCase::<RetryFileImport>::new()
        .given([requested("board:thread-1", "connection-a"), started(1), stored(1)])
        .when(retry("board:thread-1", 1, "connection-a"))
        .then_error(no_change(1));
}

#[test]
fn connection_failure_retry_changes_the_connection_first() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ConnectionUnavailable),
        ])
        .when(retry("board:thread-1", 1, "connection-b"))
        .then([
            connection_changed("board:thread-1", "connection-b"),
            retried("board:thread-1", 2),
        ]);
}

#[test]
fn connection_failure_retry_with_the_same_connection_only_retries() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ConnectionUnavailable),
        ])
        .when(retry("board:thread-1", 1, "connection-a"))
        .then([retried("board:thread-1", 2)]);
}

#[test]
fn other_failures_ignore_a_replacement_connection() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
        ])
        .when(retry("board:thread-1", 1, "connection-b"))
        .then([retried("board:thread-1", 2)]);
}

#[test]
fn unknown_import_is_not_found() {
    TestCase::<RetryFileImport>::new()
        .given_no_history()
        .when(retry("board:thread-1", 1, "connection-a"))
        .then_error(RetryFileImportError::NotFound {
            file_import_id: file_import_id(),
        });
}

#[test]
fn requester_outside_the_set_is_refused() {
    TestCase::<RetryFileImport>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
        ])
        .when(retry("board:thread-9", 1, "connection-a"))
        .then_error(RetryFileImportError::UnknownRequester {
            file_import_id: file_import_id(),
            requester: requester("board:thread-9"),
        });
}

#[test]
fn only_no_change_counts_as_success() {
    assert!(no_change(1).is_no_change());
    assert!(
        !RetryFileImportError::NotFound {
            file_import_id: file_import_id()
        }
        .is_no_change()
    );
}

/// Attempt numbers run contiguously from 1, so a recorded attempt at
/// `u32::MAX` cannot exist without `u32::MAX - 1` before it. Exhaustion itself
/// is covered by `AttemptNumber::next`.
#[test]
fn retry_over_attempt_numbers_out_of_sequence_is_corrupt_state() {
    let replayed = [
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::ProviderUnavailable),
    ]
    .iter()
    .try_fold(FileImportState::default(), |state, event| state.evolve(event))
    .unwrap();
    let mut snapshot = replayed.as_ref().clone();
    snapshot.attempts[0].number = u32::MAX;
    let state = FileImportState::from(snapshot);
    TestCase::<RetryFileImport>::new()
        .given_state(state)
        .when(retry("board:thread-1", u32::MAX, "connection-a"))
        .then_error(RetryFileImportError::CorruptState(
            StateInvariantError::AttemptOutOfSequence {
                attempt: u32::MAX,
                expected: 1,
            },
        ));
}
