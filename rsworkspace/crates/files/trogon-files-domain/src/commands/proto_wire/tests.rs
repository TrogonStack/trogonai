use std::time::Duration;

use buffa::MessageField;
use trogonai_base_proto::convert::{duration_from_std, timestamp_from_datetime};

use super::*;
use crate::commands::domain::{AbandonmentCause, DeliveryBudgetError, FetchFailureReason};
use crate::commands::tests::{
    at, attempt, budget, claim_check, connection, declared, file_import_id, import_file, provider_ref, record_stored,
    requester, tenant,
};
use crate::constants::MAX_DELIVERY_BUDGET;

fn wire_import_file() -> v1alpha1::ImportFile {
    v1alpha1::ImportFile {
        file_import_id: file_import_id().to_proto().into(),
        provider_ref: provider_ref().to_proto().into(),
        location_hint: MessageField::none(),
        declared: declared().to_proto().into(),
        connection: connection("connection-a").to_proto().into(),
        requester_ref: requester("board:thread-1").to_proto().into(),
    }
}

#[test]
fn import_file_parses_for_its_tenant() {
    assert_eq!(
        ImportFile::from_wire(&wire_import_file(), &tenant()).unwrap(),
        import_file("board:thread-1", "connection-a")
    );
}

#[test]
fn import_file_refuses_an_id_from_another_tenant() {
    let other = TenantAccount::new("tenant-b").unwrap();
    let error = ImportFile::from_wire(&wire_import_file(), &other).unwrap_err();
    assert_eq!(
        error,
        CommandWireError::FileImportIdMismatch {
            expected: FileImportId::derive(&other, &provider_ref()),
            actual: file_import_id(),
        }
    );
}

#[test]
fn import_file_needs_a_connection() {
    let mut wire = wire_import_file();
    wire.connection = MessageField::none();
    assert_eq!(
        ImportFile::from_wire(&wire, &tenant()),
        Err(CommandWireError::Missing("connection"))
    );
}

#[test]
fn retry_parses_its_floor_and_required_connection() {
    let mut wire = v1alpha1::RetryFileImport {
        file_import_id: file_import_id().to_proto().into(),
        requester_ref: requester("board:thread-1").to_proto().into(),
        failed_attempt: 2,
        connection: MessageField::none(),
    };
    assert_eq!(
        RetryFileImport::try_from(&wire),
        Err(CommandWireError::Missing("connection"))
    );

    wire.connection = connection("connection-b").to_proto().into();
    let parsed = RetryFileImport::try_from(&wire).unwrap();
    assert_eq!(parsed.failed_attempt, attempt(2));
    assert_eq!(parsed.connection, connection("connection-b"));

    wire.failed_attempt = 0;
    assert!(matches!(
        RetryFileImport::try_from(&wire),
        Err(CommandWireError::Attempt(_))
    ));
}

#[test]
fn start_parses_its_budget() {
    let mut wire = v1alpha1::StartFileImportAttempt {
        file_import_id: file_import_id().to_proto().into(),
        attempt: 1,
        started_at: timestamp_from_datetime(&at(0)).into(),
        delivery_budget: duration_from_std(Duration::from_secs(600)).unwrap().into(),
    };
    let parsed = StartFileImportAttempt::try_from(&wire).unwrap();
    assert_eq!(parsed.delivery_budget, budget());
    assert_eq!(parsed.started_at, at(0));

    wire.delivery_budget = duration_from_std(MAX_DELIVERY_BUDGET + Duration::from_secs(1))
        .unwrap()
        .into();
    assert!(matches!(
        StartFileImportAttempt::try_from(&wire),
        Err(CommandWireError::DeliveryBudget(DeliveryBudgetError::ExceedsMax { .. }))
    ));

    wire.delivery_budget = duration_from_std(Duration::ZERO).unwrap().into();
    assert!(matches!(
        StartFileImportAttempt::try_from(&wire),
        Err(CommandWireError::DeliveryBudget(_))
    ));

    wire.started_at = MessageField::none();
    assert_eq!(
        StartFileImportAttempt::try_from(&wire),
        Err(CommandWireError::Missing("started_at"))
    );
}

#[test]
fn record_stored_round_trips_the_claim_check() {
    let mut wire = v1alpha1::RecordFileStored {
        file_import_id: file_import_id().to_proto().into(),
        attempt: 1,
        claim_check: claim_check(1).to_proto().into(),
        size: 1024,
        media_type: Some("application/pdf".to_owned()),
        stored_at: timestamp_from_datetime(&at(30)).into(),
    };
    assert_eq!(RecordFileStored::try_from(&wire).unwrap(), record_stored(1));
    wire.claim_check = claim_check(2).to_proto().into();
    assert!(matches!(
        RecordFileStored::try_from(&wire),
        Err(CommandWireError::ForeignStorageRef(_))
    ));
}

#[test]
fn worker_cannot_record_an_abandonment() {
    let mut wire = v1alpha1::RecordFileFetchFailure {
        file_import_id: file_import_id().to_proto().into(),
        attempt: 1,
        reason: FetchFailureReason::NotFound.to_proto(),
        detail: None,
    };
    assert_eq!(
        RecordFileFetchFailure::try_from(&wire).unwrap().reason.reason(),
        FetchFailureReason::NotFound
    );

    wire.reason = FetchFailureReason::AttemptAbandoned.to_proto();
    assert!(matches!(
        RecordFileFetchFailure::try_from(&wire),
        Err(CommandWireError::FailureReason(_))
    ));
}

#[test]
fn abandon_parses_its_cause() {
    let mut wire = v1alpha1::AbandonFileImportAttempt {
        file_import_id: file_import_id().to_proto().into(),
        attempt: 1,
        observed_at: timestamp_from_datetime(&at(601)).into(),
        cause: AbandonmentCause::DeliveriesExhausted.to_proto(),
    };
    assert_eq!(
        AbandonFileImportAttempt::try_from(&wire).unwrap().cause,
        AbandonmentCause::DeliveriesExhausted
    );

    wire.cause = buffa::EnumValue::from(0);
    assert!(matches!(
        AbandonFileImportAttempt::try_from(&wire),
        Err(CommandWireError::AbandonmentCause(_))
    ));
}
