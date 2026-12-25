use super::*;
#[cfg(target_os = "linux")]
use trogon_sandbox_subprocess_worker::isolation::mount_plan::FsPlanError;
#[cfg(target_os = "macos")]
use trogon_sandbox_subprocess_worker::isolation::seatbelt::sbpl::SbplError;

#[test]
fn a_launch_failure_without_a_profile_cause_stays_a_launch_error() {
    let error = RuntimeError::launch(anyhow::anyhow!("fork failed"));
    assert!(matches!(error, RuntimeError::Launch(_)), "{error}");
}

#[cfg(target_os = "macos")]
#[test]
fn a_profile_the_backend_cannot_express_is_a_profile_error() {
    let cause = anyhow::Error::new(SbplError::UnsupportedGlob("a[/]b".to_string()));
    let error = RuntimeError::launch(cause.context("building the profile"));
    assert!(matches!(error, RuntimeError::Profile(_)), "{error}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_mount_plan_the_backend_cannot_express_is_a_profile_error() {
    let cause = anyhow::Error::new(FsPlanError::TooManyArguments {
        total: 99999,
        mandatory: 0,
        configured: 99999,
    });
    let error = RuntimeError::launch(cause.context("planning the mounts"));
    assert!(matches!(error, RuntimeError::Profile(_)), "{error}");
}

#[test]
fn a_reserved_vault_key_in_the_command_environment_is_refused_by_name_only() {
    let env = vec![(
        "TROGON_VAULT_SESSION_ID".to_string(),
        "session-value-under-test".to_string(),
    )];
    let error = RuntimeError::refuse_vault_binding(&env).expect_err("a vault key must be refused");
    assert!(matches!(&error, RuntimeError::VaultBindingUnsupported { name } if name == "TROGON_VAULT_SESSION_ID"));
    assert!(!format!("{error:?}").contains("session-value-under-test"));
}

#[test]
fn an_environment_without_a_reserved_vault_key_is_allowed() {
    let env = vec![("PATH".to_string(), "/usr/bin".to_string())];
    assert!(RuntimeError::refuse_vault_binding(&env).is_ok());
}
