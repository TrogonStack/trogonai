use super::*;

#[test]
fn request_path_credential_verification_stamp_gates_only_within_the_window() {
    reset_request_path_credential_verification();
    let start = UnixMillis::new(1_000_000);
    let within = |after_ms: i64| UnixMillis::new(start.as_millis() + after_ms);

    assert!(!request_path_credential_verified_recently(
        CredentialSource::TrogonaiLogin,
        start
    ));

    note_request_path_credential_verified(CredentialSource::TrogonaiLogin, start);
    assert!(request_path_credential_verified_recently(
        CredentialSource::TrogonaiLogin,
        within(1)
    ));
    assert!(!request_path_credential_verified_recently(
        CredentialSource::ChatgptSubscription,
        within(1)
    ));
    assert!(request_path_credential_verified_recently(
        CredentialSource::TrogonaiLogin,
        within(i64::from(REQUEST_PATH_VERIFIED_WINDOW_MS) - 1)
    ));
    assert!(!request_path_credential_verified_recently(
        CredentialSource::TrogonaiLogin,
        within(i64::from(REQUEST_PATH_VERIFIED_WINDOW_MS))
    ));

    reset_request_path_credential_verification();
}
