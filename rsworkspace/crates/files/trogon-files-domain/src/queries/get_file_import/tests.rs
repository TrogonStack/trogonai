use trogon_decider::Evolve;
use trogonai_base_proto::convert::timestamp_from_datetime;

use super::*;
use crate::commands::domain::FetchFailureReason;
use crate::commands::tests::{
    at, claim_check, failed, file_import_id, requested, requester, retried, shared, started, stored,
};

fn state_after(events: &[v1alpha1::FileImportEvent]) -> FileImportState {
    events
        .iter()
        .try_fold(FileImportState::default(), |state, event| state.evolve(event))
        .unwrap()
}

fn query(requester_name: &str) -> GetFileImport {
    GetFileImport {
        file_import_id: file_import_id(),
        requester: requester(requester_name),
    }
}

fn kind(response: &v1alpha1::GetFileImportResponse) -> &FileImportStatusKind {
    response.status.as_option().unwrap().kind.as_ref().unwrap()
}

#[test]
fn unrequested_import_is_not_found() {
    assert_eq!(
        query("board:thread-1").answer(&FileImportState::default()),
        Err(GetFileImportError::NotFound {
            file_import_id: file_import_id()
        })
    );
}

#[test]
fn requester_outside_the_set_is_not_found() {
    let state = state_after(&[requested("board:thread-1", "connection-a")]);
    assert_eq!(
        query("board:thread-9").answer(&state),
        Err(GetFileImportError::NotFound {
            file_import_id: file_import_id()
        })
    );
}

#[test]
fn shared_requester_reads_the_import() {
    let state = state_after(&[requested("board:thread-1", "connection-a"), shared("board:thread-2")]);
    let response = query("board:thread-2").answer(&state).unwrap();
    assert_eq!(response.latest_attempt, 1);
}

#[test]
fn unstarted_attempt_is_pending_without_a_start() {
    let state = state_after(&[requested("board:thread-1", "connection-a")]);
    let response = query("board:thread-1").answer(&state).unwrap();
    assert_eq!(response.latest_attempt, 1);
    let FileImportStatusKind::Pending(pending) = kind(&response) else {
        panic!("expected pending");
    };
    assert!(!pending.started);
}

#[test]
fn started_attempt_is_pending_with_its_start() {
    let state = state_after(&[requested("board:thread-1", "connection-a"), started(1)]);
    let response = query("board:thread-1").answer(&state).unwrap();
    let FileImportStatusKind::Pending(pending) = kind(&response) else {
        panic!("expected pending");
    };
    assert!(pending.started);
}

#[test]
fn stored_attempt_answers_its_claim_check() {
    let state = state_after(&[requested("board:thread-1", "connection-a"), started(1), stored(1)]);
    let response = query("board:thread-1").answer(&state).unwrap();
    let FileImportStatusKind::Stored(stored) = kind(&response) else {
        panic!("expected stored");
    };
    assert_eq!(stored.claim_check.as_option(), Some(&claim_check(1).to_proto()));
    assert_eq!(stored.size, 1024);
    assert_eq!(stored.media_type.as_deref(), Some("application/pdf"));
    assert_eq!(stored.stored_at.as_option(), Some(&timestamp_from_datetime(&at(30))));
}

#[test]
fn failed_attempt_answers_its_reason() {
    let state = state_after(&[
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::ConnectionUnavailable),
    ]);
    let response = query("board:thread-1").answer(&state).unwrap();
    let FileImportStatusKind::Failed(failure) = kind(&response) else {
        panic!("expected failed");
    };
    assert_eq!(failure.reason, FetchFailureReason::ConnectionUnavailable.to_proto());
    assert!(failure.retryable);
}

#[test]
fn answer_names_the_latest_attempt_not_an_earlier_outcome() {
    let state = state_after(&[
        requested("board:thread-1", "connection-a"),
        failed(1, FetchFailureReason::ProviderUnavailable),
        retried("board:thread-1", 2),
    ]);
    let response = query("board:thread-1").answer(&state).unwrap();
    assert_eq!(response.latest_attempt, 2);
    assert!(matches!(kind(&response), FileImportStatusKind::Pending(_)));
    assert_eq!(response.file_import_id.as_option(), Some(&file_import_id().to_proto()));
}

#[test]
fn wire_request_needs_both_fields() {
    let request = v1alpha1::GetFileImportRequest {
        file_import_id: file_import_id().to_proto().into(),
        requester_ref: requester("board:thread-1").to_proto().into(),
    };
    assert_eq!(GetFileImport::try_from(&request).unwrap(), query("board:thread-1"));

    let missing = v1alpha1::GetFileImportRequest {
        file_import_id: file_import_id().to_proto().into(),
        ..Default::default()
    };
    assert_eq!(
        GetFileImport::try_from(&missing),
        Err(CommandWireError::Missing("requester_ref"))
    );
}
