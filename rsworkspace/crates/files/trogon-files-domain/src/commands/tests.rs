//! Fixtures shared by the command tests, plus the tests that span commands:
//! every command's write precondition and the worker-against-sweeper race.

use std::time::Duration;

use buffa::MessageField;
use chrono::{DateTime, TimeZone, Utc};
use trogon_decider::{Decider, WritePrecondition};
use trogonai_base_proto::convert::timestamp_from_datetime;
use trogonai_files_proto::imports::v1alpha1;
use uuid::Builder;

use super::domain::{
    AttemptNumber, ClaimCheck, ConnectionResourceName, DeclaredFile, DeliveryBudget, DeliveryNonce, FetchFailureReason,
    FileImportId, ProviderFileRef, RequesterRef, Sha256Digest, SlackFileRef, StorageLocator, TenantAccount,
};
use super::{ImportFile, RecordFileStored};
use crate::constants::MAX_IMPORT_BYTES;

mod race_tests;

pub(crate) fn tenant() -> TenantAccount {
    TenantAccount::new("tenant-a").unwrap()
}

pub(crate) fn provider_ref() -> ProviderFileRef {
    ProviderFileRef::SlackFile(SlackFileRef::new("T0001", "F0001", None).unwrap())
}

pub(crate) fn file_import_id() -> FileImportId {
    FileImportId::derive(&tenant(), &provider_ref())
}

pub(crate) fn requester(name: &str) -> RequesterRef {
    RequesterRef::new(name).unwrap()
}

pub(crate) fn connection(id: &str) -> ConnectionResourceName {
    ConnectionResourceName::new("project-a", id).unwrap()
}

pub(crate) fn declared() -> DeclaredFile {
    DeclaredFile::new("report.pdf", Some("application/pdf".to_owned()), Some(1024)).unwrap()
}

pub(crate) fn attempt(number: u32) -> AttemptNumber {
    AttemptNumber::new(number).unwrap()
}

pub(crate) fn at(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap()
}

pub(crate) fn budget() -> DeliveryBudget {
    DeliveryBudget::new(Duration::from_secs(600)).unwrap()
}

/// A deterministic UUIDv7 nonce, distinct per seed.
pub(crate) fn nonce(seed: u8) -> DeliveryNonce {
    DeliveryNonce::try_from(Builder::from_unix_timestamp_millis(1_800_000_000_000, &[seed; 10]).into_uuid()).unwrap()
}

pub(crate) fn claim_check(number: u32) -> ClaimCheck {
    ClaimCheck::new(
        StorageLocator::for_delivery(&file_import_id(), attempt(number), nonce(number as u8)),
        Sha256Digest::new([7; 32]),
    )
}

pub(crate) fn import_file(requester_name: &str, connection_id: &str) -> ImportFile {
    ImportFile::new(
        &tenant(),
        provider_ref(),
        None,
        declared(),
        connection(connection_id),
        requester(requester_name),
    )
}

pub(crate) fn record_stored(number: u32) -> RecordFileStored {
    RecordFileStored {
        file_import_id: file_import_id(),
        attempt: attempt(number),
        claim_check: claim_check(number),
        size: 1024,
        media_type: Some("application/pdf".to_owned()),
        stored_at: at(30),
    }
}

fn event(case: impl Into<Option<trogonai_files_proto::imports::FileImportEventCase>>) -> v1alpha1::FileImportEvent {
    v1alpha1::FileImportEvent { event: case.into() }
}

pub(crate) fn requested(requester_name: &str, connection_id: &str) -> v1alpha1::FileImportEvent {
    event(v1alpha1::FileImportRequested {
        file_import_id: file_import_id().to_proto().into(),
        provider_ref: provider_ref().to_proto().into(),
        location_hint: MessageField::none(),
        declared: declared().to_proto().into(),
        connection: connection(connection_id).to_proto().into(),
        requester_ref: requester(requester_name).to_proto().into(),
        max_bytes: MAX_IMPORT_BYTES,
        identity_version: Some(FileImportId::IDENTITY_VERSION.into()),
    })
}

pub(crate) fn shared(requester_name: &str) -> v1alpha1::FileImportEvent {
    event(v1alpha1::FileImportShared {
        file_import_id: file_import_id().to_proto().into(),
        requester_ref: requester(requester_name).to_proto().into(),
    })
}

pub(crate) fn connection_changed(requester_name: &str, connection_id: &str) -> v1alpha1::FileImportEvent {
    event(v1alpha1::FileImportConnectionChanged {
        file_import_id: file_import_id().to_proto().into(),
        requester_ref: requester(requester_name).to_proto().into(),
        connection: connection(connection_id).to_proto().into(),
    })
}

/// Attempt `number` started at `at(0)` with the 600 second budget.
pub(crate) fn started(number: u32) -> v1alpha1::FileImportEvent {
    event(v1alpha1::FileImportAttemptStarted {
        file_import_id: file_import_id().to_proto().into(),
        attempt: number,
        started_at: timestamp_from_datetime(&at(0)).into(),
        attempt_deadline: timestamp_from_datetime(&at(600)).into(),
    })
}

pub(crate) fn stored(number: u32) -> v1alpha1::FileImportEvent {
    event(v1alpha1::FileStored {
        file_import_id: file_import_id().to_proto().into(),
        attempt: number,
        claim_check: claim_check(number).to_proto().into(),
        size: 1024,
        media_type: Some("application/pdf".to_owned()),
        stored_at: timestamp_from_datetime(&at(30)).into(),
    })
}

pub(crate) fn failed(number: u32, reason: FetchFailureReason) -> v1alpha1::FileImportEvent {
    event(v1alpha1::FileFetchFailed {
        file_import_id: file_import_id().to_proto().into(),
        attempt: number,
        reason: reason.to_proto(),
        retryable: reason.retryable_by_default(),
        detail: None,
        observed_at: MessageField::none(),
        abandonment_cause: None,
    })
}

pub(crate) fn abandoned(
    number: u32,
    cause: super::domain::AbandonmentCause,
    observed: i64,
) -> v1alpha1::FileImportEvent {
    let reason = FetchFailureReason::AttemptAbandoned;
    event(v1alpha1::FileFetchFailed {
        file_import_id: file_import_id().to_proto().into(),
        attempt: number,
        reason: reason.to_proto(),
        retryable: true,
        detail: None,
        observed_at: timestamp_from_datetime(&at(observed)).into(),
        abandonment_cause: Some(cause.to_proto()),
    })
}

pub(crate) fn retried(requester_name: &str, number: u32) -> v1alpha1::FileImportEvent {
    event(v1alpha1::FileImportRetried {
        file_import_id: file_import_id().to_proto().into(),
        requester_ref: requester(requester_name).to_proto().into(),
        attempt: number,
    })
}

#[test]
fn fixtures_put_the_claim_check_under_its_attempt() {
    assert!(
        claim_check(2)
            .storage_ref()
            .names_attempt(&file_import_id(), attempt(2))
    );
    assert!(
        !claim_check(2)
            .storage_ref()
            .names_attempt(&file_import_id(), attempt(1))
    );
}

#[test]
fn every_files_command_requires_an_unchanged_stream() {
    fn unchanged<C: Decider>() -> bool {
        matches!(C::WRITE_PRECONDITION, WritePrecondition::StreamUnchanged)
    }

    assert!(unchanged::<super::ImportFile>());
    assert!(unchanged::<super::RetryFileImport>());
    assert!(unchanged::<super::StartFileImportAttempt>());
    assert!(unchanged::<super::RecordFileStored>());
    assert!(unchanged::<super::RecordFileFetchFailure>());
    assert!(unchanged::<super::AbandonFileImportAttempt>());
}
