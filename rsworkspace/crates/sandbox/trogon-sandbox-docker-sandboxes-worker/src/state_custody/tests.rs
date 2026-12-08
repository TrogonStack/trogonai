use std::fs::File;

use crate::ProviderError;

use super::bind;

#[test]
fn a_worker_state_directory_keeps_its_docker_account() -> Result<(), ProviderError> {
    let state_dir = tempfile::tempdir()?;
    bind(state_dir.path(), "account-fingerprint")?;
    assert!(matches!(
        bind(state_dir.path(), "another-fingerprint"),
        Err(ProviderError::CustodyMismatch)
    ));
    bind(state_dir.path(), "account-fingerprint")
}

#[test]
fn a_ledger_without_an_account_binding_cannot_be_claimed() -> Result<(), ProviderError> {
    let state_dir = tempfile::tempdir()?;
    File::create(state_dir.path().join("dispatch.db"))?;
    assert!(matches!(
        bind(state_dir.path(), "account-fingerprint"),
        Err(ProviderError::CustodyMismatch)
    ));
    assert!(!state_dir.path().join("docker-account").exists());
    Ok(())
}
