use super::*;
use trogonai_harness_types::history::CompactedSummaryHistoryTurn;

#[test]
fn a_compacted_summary_turn_carries_no_execution_memory() {
    let turn = HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("summary", 2, 1));
    assert_eq!(history_execution(&turn), None);
}

#[test]
fn every_service_error_has_a_stable_failure_reason() {
    assert_eq!(
        service_failure_reason(ServiceError::AdmissionFailed),
        "admission_failed"
    );
    assert_eq!(service_failure_reason(ServiceError::ProviderFailed), "provider_failed");
    assert_eq!(service_failure_reason(ServiceError::Cancelled), "cancelled");
    assert_eq!(
        service_failure_reason(ServiceError::ToolProgressStalled),
        "tool_progress_stalled"
    );
    assert_eq!(
        service_failure_reason(ServiceError::StepLimitReached),
        "step_limit_reached"
    );
    assert_eq!(service_failure_reason(ServiceError::TokenLimitReached), "token_limit");
    assert_eq!(service_failure_reason(ServiceError::ReportDue), "report_due");
}

#[test]
fn control_lock_busy_maps_to_control_lock_busy() {
    assert_eq!(
        map_control_lock_error(control_store::LockError::Busy),
        ControlError::ControlLockBusy
    );
}

#[test]
fn a_missing_control_record_maps_to_child_not_found() {
    assert_eq!(
        map_control_load_error(control_store::LoadError::NotFound),
        ControlError::ChildNotFound
    );
}

#[test]
fn an_identity_mismatch_on_save_maps_to_control_store_failed() {
    assert_eq!(
        map_control_save_error(control_store::SaveError::IdentityMismatch),
        ControlError::ControlStoreFailed
    );
}

#[test]
fn failure_capture_is_bounded_and_keeps_the_first_cause() {
    let retained = failure_diagnostic_value("agent_turn_failed", "SessionCommitFailed");
    assert_eq!(retained.as_str(), "agent_turn_failed: SessionCommitFailed");
    let long = failure_diagnostic_value("stage", &"界".repeat(200));
    assert!(long.as_str().len() <= ModelFailureDiagnostic::MAX_BYTES);
    assert!(std::str::from_utf8(long.as_str().as_bytes()).is_ok());
    let unsafe_detail = failure_diagnostic_value("provider_http_error", "unsafe\x1b[31m");
    assert_eq!(unsafe_detail.as_str(), "provider_http_error");
}
