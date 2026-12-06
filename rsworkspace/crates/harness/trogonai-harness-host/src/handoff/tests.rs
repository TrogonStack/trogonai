use super::*;

#[test]
fn admission_metadata_and_identity_are_bounded_before_store_effects() {
    assert_eq!(WorkerAdmissionMetadata::new(Vec::new()), Err(HandoffError::Invalid));
    assert_eq!(
        WorkerAdmissionMetadata::new(vec![0; MAX_WORKER_ADMISSION_BYTES + 1]),
        Err(HandoffError::Invalid)
    );
    assert_eq!(
        WorkerAdmissionMetadata::new(vec![0; MAX_WORKER_ADMISSION_BYTES])
            .expect("exact finite metadata bound")
            .as_bytes()
            .len(),
        MAX_WORKER_ADMISSION_BYTES
    );
    assert_eq!(WorkerAdmissionId::new(""), Err(HandoffError::Invalid));
    assert_eq!(WorkerAdmissionId::new("x".repeat(129)), Err(HandoffError::Invalid));
}

#[test]
fn recovery_limit_rejects_zero_and_unbounded_host_recovery() {
    assert_eq!(RecoveryLimit::new(0), Err(HandoffError::Invalid));
    assert_eq!(RecoveryLimit::new(MAX_RECOVERY_CLAIMS + 1), Err(HandoffError::Invalid));
    assert!(RecoveryLimit::default().get() <= MAX_RECOVERY_CLAIMS);
}

#[test]
fn worker_identity_rejects_empty_overlong_and_control_values() {
    for value in ["".to_owned(), "x".repeat(129), "worker\n".to_owned()] {
        assert_eq!(WorkerId::new(value), Err(HandoffError::Invalid));
    }
}
