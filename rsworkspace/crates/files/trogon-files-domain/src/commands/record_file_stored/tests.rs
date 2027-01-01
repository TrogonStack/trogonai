use trogon_decider_testing::TestCase;

use super::*;
use crate::commands::domain::{FetchFailureReason, Sha256Digest, StorageLocator};
use crate::commands::tests::{
    at, attempt, claim_check, failed, file_import_id, nonce, record_stored, requested, retried, started, stored,
};
use crate::constants::MAX_IMPORT_BYTES;

fn store(claim: ClaimCheck, size: u64) -> Result<RecordFileStored, ForeignStorageRefError> {
    RecordFileStored::new(
        file_import_id(),
        attempt(1),
        claim,
        size,
        Some("application/pdf".to_owned()),
        at(30),
    )
}

#[test]
fn storing_the_open_attempt_closes_it() {
    TestCase::<RecordFileStored>::new()
        .given([requested("board:thread-1", "connection-a"), started(1)])
        .when(record_stored(1))
        .then([stored(1)]);
}

#[test]
fn storing_does_not_require_a_recorded_start() {
    TestCase::<RecordFileStored>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(record_stored(1))
        .then([stored(1)]);
}

#[test]
fn redelivered_store_of_the_same_object_is_no_change() {
    TestCase::<RecordFileStored>::new()
        .given([requested("board:thread-1", "connection-a"), started(1), stored(1)])
        .when(record_stored(1))
        .then_error(RecordFileStoredError::NoChange {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn second_object_for_a_stored_attempt_is_refused() {
    let other = ClaimCheck::new(
        StorageLocator::for_delivery(&file_import_id(), attempt(1), nonce(99)),
        Sha256Digest::new([7; 32]),
    );
    TestCase::<RecordFileStored>::new()
        .given([requested("board:thread-1", "connection-a"), started(1), stored(1)])
        .when(store(other, 1024).unwrap())
        .then_error(RecordFileStoredError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn store_after_a_failure_is_refused() {
    TestCase::<RecordFileStored>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            started(1),
            failed(1, FetchFailureReason::ProviderUnavailable),
        ])
        .when(record_stored(1))
        .then_error(RecordFileStoredError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn stale_attempt_result_is_refused_after_a_retry() {
    TestCase::<RecordFileStored>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
            retried("board:thread-1", 2),
        ])
        .when(record_stored(1))
        .then_error(RecordFileStoredError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}

#[test]
fn foreign_storage_ref_is_rejected_at_construction() {
    assert_eq!(
        store(claim_check(2), 1024),
        Err(ForeignStorageRefError {
            file_import_id: file_import_id(),
            attempt: attempt(1),
            storage_ref: claim_check(2).storage_ref().as_str().to_owned(),
        })
    );
}

#[test]
fn object_over_the_cap_is_refused() {
    let command = store(claim_check(1), MAX_IMPORT_BYTES + 1).unwrap();
    TestCase::<RecordFileStored>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(command)
        .then_error(RecordFileStoredError::TooLarge {
            size: MAX_IMPORT_BYTES + 1,
            max_bytes: MAX_IMPORT_BYTES,
        });
}

#[test]
fn object_at_the_cap_is_stored() {
    let command = store(claim_check(1), MAX_IMPORT_BYTES).unwrap();
    let result = TestCase::<RecordFileStored>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(command);
    let mut expected = stored(1);
    if let Some(trogonai_files_proto::imports::FileImportEventCase::FileStored(event)) = &mut expected.event {
        event.size = MAX_IMPORT_BYTES;
    }
    result.then([expected]);
}

#[test]
fn unknown_attempt_is_refused() {
    TestCase::<RecordFileStored>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(record_stored(2))
        .then_error(RecordFileStoredError::UnknownAttempt {
            file_import_id: file_import_id(),
            attempt: attempt(2),
        });
}

#[test]
fn oversized_object_for_a_closed_attempt_is_attempt_closed() {
    let command = store(claim_check(1), MAX_IMPORT_BYTES + 1).unwrap();
    TestCase::<RecordFileStored>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::NotFound),
        ])
        .when(command)
        .then_error(RecordFileStoredError::AttemptClosed {
            file_import_id: file_import_id(),
            attempt: attempt(1),
        });
}
