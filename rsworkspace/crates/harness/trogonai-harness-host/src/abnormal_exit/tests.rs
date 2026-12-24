use super::*;

#[test]
fn a_host_with_no_handlers_says_so() {
    assert!(matches!(
        NoAbnormalExitHandlers.install("").err(),
        Some(AbnormalExitError::Unsupported)
    ));
}

#[test]
fn wasm_and_windows_targets_do_not_offer_job_control() {
    assert!(!supports_terminal_job_control(Target::Wasm(OperatingSystem::Linux)));
    assert!(!supports_terminal_job_control(Target::Native(OperatingSystem::Windows)));
}
