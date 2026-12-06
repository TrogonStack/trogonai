use super::*;

#[test]
fn a_recovery_report_is_fully_reconciled_only_with_no_busy_or_failed_sessions() {
    assert!(RecoveryReport::default().fully_reconciled());
    assert!(
        !RecoveryReport {
            sessions_external_busy: 1,
            ..RecoveryReport::default()
        }
        .fully_reconciled()
    );
    assert!(
        !RecoveryReport {
            sessions_failed: 1,
            ..RecoveryReport::default()
        }
        .fully_reconciled()
    );
}
