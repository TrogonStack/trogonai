#[test]
fn protected_probe_list_covers_actual_credential_audit_event() {
    assert!(super::protected_subjects().contains(&"sandbox.audit.credentials.event"));
}
