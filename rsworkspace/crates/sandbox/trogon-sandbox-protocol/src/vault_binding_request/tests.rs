use super::*;
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn unbound_leases_are_accepted() {
    assert!(refuse_vault_binding(ProviderKind::Modal, None, "why").is_ok());
}

#[test]
fn a_refusal_does_not_carry_the_session() -> TestResult {
    let binding = serde_json::from_value(json!({"session_id":"session-xyz","inject_hosts":["api.example.com"]}))?;
    let error = refuse_vault_binding(ProviderKind::E2b, Some(&binding), "no proxy")
        .err()
        .ok_or("expected refusal")?;
    assert_eq!(error.provider(), ProviderKind::E2b);
    assert_eq!(error.reason(), "no proxy");
    assert!(!format!("{error} {error:?}").contains("session-xyz"));
    Ok(())
}
