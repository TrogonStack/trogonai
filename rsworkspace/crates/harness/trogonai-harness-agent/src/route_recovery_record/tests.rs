use trogonai_harness_types::Attempt;
use trogonai_harness_types::ModelFailureDiagnostic;
use trogonai_harness_types::recovery::{ModelRecoveryCause, PausedRecovery};

use super::*;

#[test]
fn write_route_recovery_body_omits_absent_facts_for_terminal_errors() {
    let status = RouteRecoveryStatus::new(RouteRecoveryKind::TerminalProviderError(PausedRecovery {
        attempt: Attempt::new(3, 3),
        cause: ModelRecoveryCause::ProviderUnavailable,
        action: None,
        diagnostic: Some(ModelFailureDiagnostic::new("TestProviderSerializationFailed")),
    }));
    let body = write_route_recovery_body(&status);
    assert!(body.contains("kind: terminal_provider_error"));
    assert!(body.contains("attempt: 3/3"));
    assert!(body.contains("diagnostic: TestProviderSerializationFailed"));
    assert!(!body.contains("retry delay:"));
}

#[test]
fn route_recovery_notice_tone_follows_footer_tone() {
    let status = RouteRecoveryStatus::new(RouteRecoveryKind::AutoRecovered {
        attempt: Attempt::new(2, 3),
    });
    assert_eq!(route_recovery_notice_tone(&status), NoticeTone::Success);
}
