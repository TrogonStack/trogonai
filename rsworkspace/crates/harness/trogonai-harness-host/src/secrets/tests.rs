use super::*;

#[test]
fn a_host_with_no_credential_storage_reports_a_key_missing_rather_than_unavailable() {
    let presence = futures_executor::block_on(NoSecretStore.presence("api_key"));
    assert_eq!(presence, SecretStorePresence::Missing);
}

#[test]
fn a_store_that_cannot_prompt_says_so_rather_than_failing() {
    let asked = futures_executor::block_on(NoSecretStore.store_interactive("api_key"));
    assert!(
        matches!(asked, Ok(false)),
        "a caller that can prompt itself needs a no, not an error"
    );
}
