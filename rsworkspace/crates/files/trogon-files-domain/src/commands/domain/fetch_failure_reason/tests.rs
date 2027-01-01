use super::*;

const ALL: [FetchFailureReason; 10] = [
    FetchFailureReason::NotFound,
    FetchFailureReason::AccessDenied,
    FetchFailureReason::TooLarge,
    FetchFailureReason::UnsupportedSource,
    FetchFailureReason::IntegrityMismatch,
    FetchFailureReason::ConnectionUnavailable,
    FetchFailureReason::CredentialEcho,
    FetchFailureReason::AttemptAbandoned,
    FetchFailureReason::ProviderUnavailable,
    FetchFailureReason::StorageUnavailable,
];

#[test]
fn every_reason_roundtrips_through_proto() {
    for reason in ALL {
        assert_eq!(FetchFailureReason::try_from(&reason.to_proto()), Ok(reason));
    }
}

#[test]
fn unspecified_and_unknown_values_are_refused() {
    let unspecified = EnumValue::from(file_types::FetchFailureReason::FETCH_FAILURE_REASON_UNSPECIFIED);
    assert_eq!(
        FetchFailureReason::try_from(&unspecified),
        Err(FetchFailureReasonError::Unknown { value: 0 })
    );
    let unknown = EnumValue::<file_types::FetchFailureReason>::from(99);
    assert_eq!(
        FetchFailureReason::try_from(&unknown),
        Err(FetchFailureReasonError::Unknown { value: 99 })
    );
}

#[test]
fn default_retryability_follows_the_adr_table() {
    let retryable: Vec<_> = ALL.into_iter().filter(|r| r.retryable_by_default()).collect();
    assert_eq!(
        retryable,
        vec![
            FetchFailureReason::IntegrityMismatch,
            FetchFailureReason::ConnectionUnavailable,
            FetchFailureReason::AttemptAbandoned,
            FetchFailureReason::ProviderUnavailable,
            FetchFailureReason::StorageUnavailable,
        ]
    );
}

#[test]
fn the_worker_cannot_record_an_abandonment() {
    assert_eq!(
        RecordableFailureReason::new(FetchFailureReason::AttemptAbandoned),
        Err(FetchFailureReasonError::ReservedForAbandonment)
    );
    assert_eq!(
        RecordableFailureReason::new(FetchFailureReason::NotFound)
            .unwrap()
            .reason(),
        FetchFailureReason::NotFound
    );
}
