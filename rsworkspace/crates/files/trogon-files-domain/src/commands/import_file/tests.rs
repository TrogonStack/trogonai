use trogon_decider::Evolve;
use trogon_decider::testing::TestCase;

use trogonai_proto::files::imports::FileImportEventCase;

use super::*;
use crate::commands::domain::{FetchFailureReason, GitHubReleaseAssetRef, SlackFileRef};
use crate::commands::state::{FileImportState, StateInvariantError};
use crate::commands::tests::{
    connection_changed, failed, file_import_id, import_file, requested, retried, shared, started, stored, tenant,
};

#[test]
fn first_request_opens_the_import() {
    TestCase::<ImportFile>::new()
        .given_no_history()
        .when(import_file("board:thread-1", "connection-a"))
        .then([requested("board:thread-1", "connection-a")]);
}

#[test]
fn same_provider_file_maps_to_the_same_import() {
    let first = import_file("board:thread-1", "connection-a");
    let second = import_file("board:thread-2", "connection-b");
    assert_eq!(first.file_import_id(), second.file_import_id());
}

#[test]
fn another_tenant_gets_another_import() {
    let other = ImportFile::new(
        &TenantAccount::new("tenant-b").unwrap(),
        crate::commands::tests::provider_ref(),
        None,
        crate::commands::tests::declared(),
        crate::commands::tests::connection("connection-a"),
        crate::commands::tests::requester("board:thread-1"),
    );
    assert_ne!(other.file_import_id(), &file_import_id());
    assert_eq!(tenant().as_str(), "tenant-a");
}

#[test]
fn later_requester_joins_the_requester_set() {
    TestCase::<ImportFile>::new()
        .given([requested("board:thread-1", "connection-a")])
        .when(import_file("board:thread-2", "connection-a"))
        .then([shared("board:thread-2")]);
}

#[test]
fn later_requester_joins_a_stored_import_without_another_download() {
    TestCase::<ImportFile>::new()
        .given([requested("board:thread-1", "connection-a"), started(1), stored(1)])
        .when(import_file("board:thread-2", "connection-b"))
        .then([shared("board:thread-2")]);
}

#[test]
fn repeated_request_is_no_change() {
    TestCase::<ImportFile>::new()
        .given([requested("board:thread-1", "connection-a"), shared("board:thread-2")])
        .when(import_file("board:thread-2", "connection-a"))
        .then_error(ImportFileError::NoChange {
            file_import_id: file_import_id(),
        });
}

#[test]
fn connection_changes_only_after_a_connection_failure() {
    TestCase::<ImportFile>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ConnectionUnavailable),
        ])
        .when(import_file("board:thread-2", "connection-b"))
        .then([
            shared("board:thread-2"),
            connection_changed("board:thread-2", "connection-b"),
        ]);
}

#[test]
fn known_requester_leaves_a_failed_connection_to_retry() {
    TestCase::<ImportFile>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ConnectionUnavailable),
        ])
        .when(import_file("board:thread-1", "connection-b"))
        .then_error(ImportFileError::NoChange {
            file_import_id: file_import_id(),
        });
}

#[test]
fn retried_import_never_restores_an_older_connection() {
    TestCase::<ImportFile>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ConnectionUnavailable),
            shared("board:thread-2"),
            connection_changed("board:thread-2", "connection-b"),
            shared("board:thread-3"),
            connection_changed("board:thread-3", "connection-c"),
        ])
        .when(import_file("board:thread-2", "connection-b"))
        .then_error(ImportFileError::NoChange {
            file_import_id: file_import_id(),
        });
}

#[test]
fn new_requester_replaces_a_connection_another_command_replaced() {
    TestCase::<ImportFile>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ConnectionUnavailable),
            shared("board:thread-2"),
            connection_changed("board:thread-2", "connection-b"),
        ])
        .when(import_file("board:thread-3", "connection-c"))
        .then([
            shared("board:thread-3"),
            connection_changed("board:thread-3", "connection-c"),
        ]);
}

#[test]
fn other_failures_keep_the_recorded_connection() {
    TestCase::<ImportFile>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ProviderUnavailable),
        ])
        .when(import_file("board:thread-1", "connection-b"))
        .then_error(ImportFileError::NoChange {
            file_import_id: file_import_id(),
        });
}

#[test]
fn open_attempt_keeps_the_recorded_connection() {
    TestCase::<ImportFile>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ConnectionUnavailable),
            retried("board:thread-1", 2),
        ])
        .when(import_file("board:thread-1", "connection-b"))
        .then_error(ImportFileError::NoChange {
            file_import_id: file_import_id(),
        });
}

#[test]
fn same_connection_after_a_connection_failure_is_no_change() {
    TestCase::<ImportFile>::new()
        .given([
            requested("board:thread-1", "connection-a"),
            failed(1, FetchFailureReason::ConnectionUnavailable),
        ])
        .when(import_file("board:thread-1", "connection-a"))
        .then_error(ImportFileError::NoChange {
            file_import_id: file_import_id(),
        });
}

#[test]
fn recorded_import_for_another_provider_file_is_refused() {
    let github =
        ProviderFileRef::GitHubReleaseAsset(GitHubReleaseAssetRef::new(1, 2, 3, "owner", "repo", None).unwrap());
    let mut event = requested("board:thread-1", "connection-a");
    if let Some(trogonai_proto::files::imports::FileImportEventCase::FileImportRequested(requested)) = &mut event.event
    {
        requested.provider_ref = github.to_proto().into();
    }
    TestCase::<ImportFile>::new()
        .given([event])
        .when(import_file("board:thread-1", "connection-a"))
        .then_error(ImportFileError::ProviderRefMismatch {
            file_import_id: file_import_id(),
        });
}

#[test]
fn only_no_change_counts_as_success() {
    assert!(
        ImportFileError::NoChange {
            file_import_id: file_import_id()
        }
        .is_no_change()
    );
    assert!(
        !ImportFileError::ProviderRefMismatch {
            file_import_id: file_import_id()
        }
        .is_no_change()
    );
}

fn github_asset(owner: &str, repo: &str) -> ProviderFileRef {
    ProviderFileRef::GitHubReleaseAsset(GitHubReleaseAssetRef::new(1, 2, 3, owner, repo, None).unwrap())
}

#[test]
fn renamed_repository_still_names_the_same_import() {
    let command = ImportFile::new(
        &tenant(),
        github_asset("owner2", "repo2"),
        None,
        crate::commands::tests::declared(),
        crate::commands::tests::connection("connection-a"),
        crate::commands::tests::requester("board:thread-2"),
    );
    let id = command.file_import_id().to_proto();
    let mut request = requested("board:thread-1", "connection-a");
    if let Some(FileImportEventCase::FileImportRequested(requested)) = &mut request.event {
        requested.file_import_id = id.clone().into();
        requested.provider_ref = github_asset("owner", "repo").to_proto().into();
    }
    let mut share = shared("board:thread-2");
    if let Some(FileImportEventCase::FileImportShared(shared)) = &mut share.event {
        shared.file_import_id = id.into();
    }
    assert_eq!(
        ImportFile::new(
            &tenant(),
            github_asset("owner", "repo"),
            None,
            crate::commands::tests::declared(),
            crate::commands::tests::connection("connection-a"),
            crate::commands::tests::requester("board:thread-1"),
        )
        .file_import_id(),
        command.file_import_id()
    );
    TestCase::<ImportFile>::new()
        .given([request])
        .when(command)
        .then([share]);
}

fn requested_with_provider_ref(
    provider_ref: trogonai_proto::files::types_v1alpha1::ProviderFileRef,
) -> v1alpha1::FileImportEvent {
    let mut event = requested("board:thread-1", "connection-a");
    if let Some(FileImportEventCase::FileImportRequested(requested)) = &mut event.event {
        requested.provider_ref = provider_ref.into();
    }
    event
}

#[test]
fn recorded_import_for_another_revision_is_refused() {
    let revised = ProviderFileRef::SlackFile(SlackFileRef::new("T0001", "F0001", Some("r2".to_owned())).unwrap());
    TestCase::<ImportFile>::new()
        .given([requested_with_provider_ref(revised.to_proto())])
        .when(import_file("board:thread-1", "connection-a"))
        .then_error(ImportFileError::ProviderRefMismatch {
            file_import_id: file_import_id(),
        });
}

#[test]
fn unreadable_recorded_provider_ref_is_corrupt_state() {
    TestCase::<ImportFile>::new()
        .given([requested_with_provider_ref(Default::default())])
        .when(import_file("board:thread-1", "connection-a"))
        .then_error(ImportFileError::CorruptState(
            StateInvariantError::UnreadableProviderRef,
        ));
}

#[test]
fn missing_recorded_provider_ref_is_corrupt_state() {
    let mut snapshot = FileImportState::default()
        .evolve(&requested("board:thread-1", "connection-a"))
        .unwrap()
        .as_ref()
        .clone();
    snapshot.provider_ref = buffa::MessageField::none();
    TestCase::<ImportFile>::new()
        .given_state(FileImportState::from(snapshot))
        .when(import_file("board:thread-1", "connection-a"))
        .then_error(ImportFileError::CorruptState(StateInvariantError::MissingProviderRef));
}
