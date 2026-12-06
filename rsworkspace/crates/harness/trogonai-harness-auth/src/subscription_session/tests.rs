use trogonai_harness_types::CredentialAccountIdError;

use super::*;

fn sample() -> SubscriptionSession {
    SubscriptionSession {
        access_token: Credential::new("header.payload.signature").expect("a token"),
        refresh_token: Credential::new("refresh").expect("a token"),
        expires_at: UnixMillis::new(1234),
        account_id: "rust-acct-123".to_owned(),
    }
}

#[test]
fn a_subscription_session_round_trips_without_exposing_token_fields_to_structure() {
    let session = sample();
    let encoded = session.encode();
    let decoded = SubscriptionSession::parse(encoded.expose()).expect("its own encoding");
    assert_eq!(decoded, session);
}

#[test]
fn refresh_deadline_keeps_a_one_minute_safety_margin() {
    assert_eq!(
        subscription_refresh_deadline(UnixMillis::new(100_000)).as_millis(),
        40_000
    );
    assert_eq!(subscription_refresh_deadline(UnixMillis::new(10_000)).as_millis(), 0);
}

#[test]
fn account_identifiers_unsafe_for_http_headers_are_refused() {
    let invalid = r#"{"version":1,"access_token":"access","refresh_token":"refresh","expires_at_ms":1000,"account_id":"acct\r\ninjected"}"#;
    assert_eq!(
        SubscriptionSession::parse(invalid.as_bytes()),
        Err(SubscriptionSessionError::Malformed)
    );
}

#[test]
fn valid_account_id_matches_credential_account_id_rules() {
    assert!(valid_account_id("rust-acct-123"));
    assert!(!valid_account_id(""));
    assert!(!valid_account_id("acct\r\ninjected"));
    assert!(!valid_account_id(&"a".repeat(1025)));
    assert!(CredentialAccountId::parse("rust-acct-123").is_ok());
    assert_eq!(CredentialAccountId::parse(""), Err(CredentialAccountIdError));
}
