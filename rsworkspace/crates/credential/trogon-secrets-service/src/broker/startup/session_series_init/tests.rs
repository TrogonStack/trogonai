use std::io::Write as _;

use super::*;

#[test]
fn unsafe_history_covers_resurrection_gaps_and_incarnation_changes() {
    assert!(is_unsafe_history(
        &OldestRetainedSessionGenerationError::IncompleteHistory
    ));
    assert!(is_unsafe_history(
        &OldestRetainedSessionGenerationError::MalformedEnvelope
    ));
    assert!(is_unsafe_history(&OldestRetainedSessionGenerationError::StreamChanged));
    assert!(is_unsafe_history(
        &OldestRetainedSessionGenerationError::ConflictingWraps
    ));
    assert!(is_unsafe_history(&OldestRetainedSessionGenerationError::TooLarge));
    assert!(!is_unsafe_history(&OldestRetainedSessionGenerationError::Series));
    assert!(!is_unsafe_history(
        &OldestRetainedSessionGenerationError::ProfileSeriesMismatch
    ));
}

#[test]
fn trusted_series_binds_account_tenant_to_session_events_only() {
    let tenant = TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).expect("tenant");
    let series = trusted_series(&tenant).expect("series");
    assert_eq!(series.tenant().as_str(), tenant.as_str());
    assert!(matches!(
        series.store(),
        trogon_sealing::StoreName::Stream(stream) if stream.as_str() == SESSION_EVENTS_STORE
    ));
}

#[test]
fn map_initialize_preserves_tombstone_and_already_initialized() {
    assert!(matches!(
        map_initialize_error(SessionGenerationError::AlreadyInitialized),
        SessionSeriesOperatorError::AlreadyInitialized
    ));
    assert!(matches!(
        map_initialize_error(SessionGenerationError::Tombstone),
        SessionSeriesOperatorError::UnsafeRestore(UnsafeSessionSeriesRestore::Tombstone)
    ));
    assert!(matches!(
        map_initialize_error(SessionGenerationError::Series),
        SessionSeriesOperatorError::Confirmation
    ));
}

#[test]
fn post_create_verification_advises_inspection_without_sources_or_retry() -> std::io::Result<()> {
    let error = SessionSeriesOperatorError::PostCreateVerification;
    let mut diagnostic = Vec::new();
    write!(diagnostic, "{error}")?;
    assert_eq!(diagnostic, b"Session series creation is uncertain. Inspect the registry and retained history and do not retry automatically");
    assert!(std::error::Error::source(&error).is_none());
    Ok(())
}
