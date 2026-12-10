use trogon_decider_runtime::{CommandAuthorizer, CommandPrincipal, PrincipalId, PrincipalKind};

use super::*;
use crate::commands::domain::{AbandonmentCause, FetchFailureReason, RecordableFailureReason};
use crate::commands::tests::{at, attempt, budget, file_import_id, import_file, record_stored, requester};

fn principals() -> FilesPrincipals {
    FilesPrincipals {
        board: PrincipalId::new("board").unwrap(),
        worker: PrincipalId::new("files-worker").unwrap(),
        sweeper: PrincipalId::new("files-sweeper").unwrap(),
    }
}

fn service(id: &str) -> CommandPrincipal {
    CommandPrincipal::new(PrincipalKind::Service, PrincipalId::new(id).unwrap())
}

fn retry() -> RetryFileImport {
    RetryFileImport {
        file_import_id: file_import_id(),
        requester: requester("board:thread-1"),
        failed_attempt: attempt(1),
        connection: crate::commands::tests::connection("connection-a"),
    }
}

fn start() -> StartFileImportAttempt {
    StartFileImportAttempt {
        file_import_id: file_import_id(),
        attempt: attempt(1),
        started_at: at(0),
        delivery_budget: budget(),
    }
}

fn failure() -> RecordFileFetchFailure {
    RecordFileFetchFailure {
        file_import_id: file_import_id(),
        attempt: attempt(1),
        reason: RecordableFailureReason::new(FetchFailureReason::NotFound).unwrap(),
        detail: None,
    }
}

fn abandon() -> AbandonFileImportAttempt {
    AbandonFileImportAttempt {
        file_import_id: file_import_id(),
        attempt: attempt(1),
        observed_at: at(601),
        cause: AbandonmentCause::DeadlinePassed,
    }
}

fn query() -> GetFileImport {
    GetFileImport {
        file_import_id: file_import_id(),
        requester: requester("board:thread-1"),
    }
}

fn allows<C: FilesCommand>(principal: &CommandPrincipal, command: &C) -> bool {
    FileImportAuthorizer::new(principals())
        .authorize(principal, command)
        .is_ok()
}

#[test]
fn board_requests_retries_and_reads_imports() {
    let board = service("board");
    assert!(allows(&board, &import_file("board:thread-1", "connection-a")));
    assert!(allows(&board, &retry()));
    assert!(allows(&board, &query()));
    assert!(!allows(&board, &start()));
    assert!(!allows(&board, &record_stored(1)));
    assert!(!allows(&board, &failure()));
    assert!(!allows(&board, &abandon()));
}

#[test]
fn worker_records_attempt_results_only() {
    let worker = service("files-worker");
    assert!(allows(&worker, &start()));
    assert!(allows(&worker, &record_stored(1)));
    assert!(allows(&worker, &failure()));
    assert!(!allows(&worker, &import_file("board:thread-1", "connection-a")));
    assert!(!allows(&worker, &retry()));
    assert!(!allows(&worker, &query()));
    assert!(!allows(&worker, &abandon()));
}

#[test]
fn sweeper_abandons_attempts_only() {
    let sweeper = service("files-sweeper");
    assert!(allows(&sweeper, &abandon()));
    assert!(!allows(&sweeper, &import_file("board:thread-1", "connection-a")));
    assert!(!allows(&sweeper, &start()));
    assert!(!allows(&sweeper, &record_stored(1)));
    assert!(!allows(&sweeper, &failure()));
    assert!(!allows(&sweeper, &retry()));
    assert!(!allows(&sweeper, &query()));
}

#[test]
fn role_id_held_by_a_non_service_principal_is_refused() {
    let person = CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("board").unwrap());
    assert!(!allows(&person, &import_file("board:thread-1", "connection-a")));
    let agent = CommandPrincipal::new(PrincipalKind::Agent, PrincipalId::new("files-worker").unwrap());
    assert!(!allows(&agent, &start()));
}

#[test]
fn unknown_service_is_refused() {
    assert!(!allows(
        &service("someone-else"),
        &import_file("board:thread-1", "connection-a")
    ));
}

#[test]
fn each_role_maps_to_its_principal() {
    let principals = principals();
    assert_eq!(principals.for_role(FilesRole::Board).as_str(), "board");
    assert_eq!(principals.for_role(FilesRole::Worker).as_str(), "files-worker");
    assert_eq!(principals.for_role(FilesRole::Sweeper).as_str(), "files-sweeper");
}
