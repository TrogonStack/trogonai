use super::*;

#[test]
fn a_previous_close_standing_is_an_error() {
    assert!(matches!(
        require_close_candidate(CloseCommitOutcome::Previous(StoreError::CloseIntentCommitted)),
        Err(RequireCloseCandidateError::Previous(StoreError::CloseIntentCommitted))
    ));
}

#[test]
fn a_committed_close_with_no_deferred_error_carries_none() {
    assert!(matches!(
        require_close_candidate(CloseCommitOutcome::Candidate(None)),
        Ok(None)
    ));
}

#[test]
fn a_committed_close_with_a_deferred_error_carries_it_for_a_caller_to_log() {
    assert!(matches!(
        require_close_candidate(CloseCommitOutcome::Candidate(Some(StoreError::CloseIntentCommitted))),
        Ok(Some(StoreError::CloseIntentCommitted))
    ));
}

#[test]
fn an_indeterminate_close_reconciliation_is_an_error() {
    assert!(matches!(
        require_close_candidate(CloseCommitOutcome::Indeterminate(StoreError::CloseIntentCommitted)),
        Err(RequireCloseCandidateError::Indeterminate(
            StoreError::CloseIntentCommitted
        ))
    ));
}
