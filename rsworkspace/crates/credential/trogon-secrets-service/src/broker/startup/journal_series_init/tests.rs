use std::io::Write as _;

use trogon_key_custody::journal_generation::JournalStore;

use super::*;

#[test]
fn unsafe_history_covers_resurrection_gaps_and_incarnation_changes() {
    assert!(is_unsafe_history(
        &OldestRetainedJournalGenerationError::IncompleteHistory
    ));
    assert!(is_unsafe_history(
        &OldestRetainedJournalGenerationError::MalformedEnvelope
    ));
    assert!(is_unsafe_history(&OldestRetainedJournalGenerationError::StreamChanged));
    assert!(is_unsafe_history(
        &OldestRetainedJournalGenerationError::ConflictingWraps
    ));
    assert!(is_unsafe_history(&OldestRetainedJournalGenerationError::TooLarge));
    assert!(!is_unsafe_history(&OldestRetainedJournalGenerationError::Series));
    assert!(!is_unsafe_history(&OldestRetainedJournalGenerationError::Profile));
}

#[test]
fn trusted_series_binds_account_tenant_to_selected_journal_store_only() {
    let tenant = TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).expect("tenant");
    for store in [JournalStore::PrimaryCompletions, JournalStore::SenderRecoveries] {
        let series = trusted_series(&tenant, store).expect("series");
        assert_eq!(series.tenant().as_str(), tenant.as_str());
        assert!(matches!(
            series.store(),
            trogon_sealing::StoreName::Stream(stream) if stream.as_str() == store.as_str()
        ));
    }
}

#[test]
fn map_initialize_preserves_tombstone_already_initialized_and_uncertain_writes() {
    assert!(matches!(
        map_initialize_error(JournalGenerationError::AlreadyInitialized),
        JournalSeriesOperatorError::AlreadyInitialized
    ));
    assert!(matches!(
        map_initialize_error(JournalGenerationError::Tombstone),
        JournalSeriesOperatorError::UnsafeRestore(UnsafeJournalSeriesRestore::Tombstone)
    ));
    assert!(matches!(
        map_initialize_error(JournalGenerationError::Series),
        JournalSeriesOperatorError::Confirmation
    ));
}

#[test]
fn post_create_verification_advises_inspection_without_sources_or_retry() -> std::io::Result<()> {
    let error = JournalSeriesOperatorError::PostCreateVerification;
    let mut diagnostic = Vec::new();
    write!(diagnostic, "{error}")?;
    assert_eq!(
        diagnostic,
        b"Journal series creation is uncertain. Inspect the registry and retained history and do not retry automatically"
    );
    assert!(std::error::Error::source(&error).is_none());
    Ok(())
}
