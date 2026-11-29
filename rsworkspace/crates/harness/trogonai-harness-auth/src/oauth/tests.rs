use trogonai_harness_types::UnixMillis;

use super::{
    DEFAULT_SCOPE, OAuthError, TokenTypeHint, expiry_timestamp, missing_granted_scope, parse_device_authorization,
    parse_metadata, parse_token_set, rejection,
};

#[test]
fn a_reduced_grant_names_the_scope_the_issuer_withheld() {
    assert_eq!(missing_granted_scope(DEFAULT_SCOPE, DEFAULT_SCOPE), None);
    assert_eq!(missing_granted_scope("openid", "openid email profile"), None);
    assert_eq!(
        missing_granted_scope("openid offline_access", "openid"),
        Some("offline_access")
    );
    // The scope the runtime used to request was never advertised, so every grant
    // dropped it.
    assert_eq!(
        missing_granted_scope("openid offline_access use:ai-gateway", DEFAULT_SCOPE),
        Some("use:ai-gateway")
    );
    assert_eq!(missing_granted_scope("", "openid"), None);
    assert_eq!(missing_granted_scope("openid  offline_access", DEFAULT_SCOPE), None);
}

#[test]
fn an_expiry_is_now_plus_the_duration_the_issuer_gave() {
    assert_eq!(
        expiry_timestamp(UnixMillis::new(1_000), 10),
        Ok(UnixMillis::new(11_000))
    );
}

#[test]
fn a_duration_that_cannot_expire_in_the_future_is_refused() {
    for seconds in [0, -1, i64::MAX] {
        assert_eq!(
            expiry_timestamp(UnixMillis::new(1_000), seconds),
            Err(OAuthError::InvalidResponse),
            "expires_in of {seconds} is not a usable duration"
        );
    }
    assert_eq!(
        expiry_timestamp(UnixMillis::new(i64::MAX), 1),
        Err(OAuthError::InvalidResponse)
    );
}

#[test]
fn metadata_carries_the_three_endpoints_the_flow_needs() {
    let metadata = parse_metadata(
        br#"{"issuer":"https://issuer.test",
             "device_authorization_endpoint":"https://issuer.test/device",
             "token_endpoint":"https://issuer.test/token",
             "revocation_endpoint":"https://issuer.test/revoke"}"#,
    )
    .expect("a whole discovery document");
    assert_eq!(metadata.issuer, "https://issuer.test");
    assert_eq!(metadata.device_authorization_endpoint, "https://issuer.test/device");
    assert_eq!(metadata.token_endpoint, "https://issuer.test/token");
    assert_eq!(
        metadata.revocation_endpoint.as_deref(),
        Some("https://issuer.test/revoke")
    );
}

#[test]
fn an_issuer_that_offers_no_revocation_is_still_an_issuer() {
    let metadata = parse_metadata(
        br#"{"issuer":"https://issuer.test",
             "device_authorization_endpoint":"https://issuer.test/device",
             "token_endpoint":"https://issuer.test/token"}"#,
    )
    .expect("revocation is optional");
    assert_eq!(metadata.revocation_endpoint, None);
}

#[test]
fn a_document_missing_an_endpoint_is_not_a_document() {
    let outcome = parse_metadata(br#"{"issuer":"https://issuer.test","token_endpoint":"https://issuer.test/token"}"#);
    assert_eq!(outcome, Err(OAuthError::InvalidResponse));
}

#[test]
fn a_device_authorization_keeps_its_code_secret_and_its_codes_apart() {
    let device = parse_device_authorization(
        br#"{"device_code":"device","user_code":"CODE",
             "verification_uri":"https://issuer.test/verify",
             "verification_uri_complete":"https://issuer.test/verify?code=CODE",
             "expires_in":600,"interval":5}"#,
    )
    .expect("a whole device authorization");
    assert_eq!(device.device_code.expose(), "device");
    assert_eq!(device.user_code, "CODE");
    assert_eq!(device.expires_in_seconds, 600);
    assert_eq!(device.interval_seconds, 5);
    assert_eq!(format!("{:?}", device.device_code), "Credential(6 bytes redacted)");
}

#[test]
fn an_issuer_that_names_no_poll_interval_is_polled_every_five_seconds() {
    let device = parse_device_authorization(
        br#"{"device_code":"device","user_code":"CODE",
             "verification_uri":"https://issuer.test/verify","expires_in":600}"#,
    )
    .expect("interval is optional");
    assert_eq!(device.interval_seconds, 5);
    assert_eq!(device.verification_uri_complete, None);
}

#[test]
fn an_interval_that_is_not_a_whole_number_of_seconds_falls_back_to_five() {
    for body in [
        &br#"{"device_code":"d","user_code":"C","verification_uri":"u","expires_in":600,"interval":"5"}"#[..],
        &br#"{"device_code":"d","user_code":"C","verification_uri":"u","expires_in":600,"interval":2.5}"#[..],
        &br#"{"device_code":"d","user_code":"C","verification_uri":"u","expires_in":600,"interval":null}"#[..],
    ] {
        let device = parse_device_authorization(body).expect("a usable device authorization");
        assert_eq!(device.interval_seconds, 5);
    }
}

#[test]
fn a_token_set_carries_both_tokens_and_what_was_granted() {
    let token = parse_token_set(
        br#"{"access_token":"access","refresh_token":"refresh","expires_in":3600,
             "scope":"openid offline_access","token_type":"Bearer"}"#,
    )
    .expect("a whole token response");
    assert_eq!(token.access_token.expose(), "access");
    assert_eq!(
        token
            .refresh_token
            .as_ref()
            .map(trogonai_harness_types::Credential::expose),
        Some("refresh")
    );
    assert_eq!(token.expires_in_seconds, 3600);
    assert_eq!(token.scope, DEFAULT_SCOPE);
    assert_eq!(token.token_type, "Bearer");
}

#[test]
fn a_token_type_that_is_not_a_bearer_token_is_refused_however_it_is_spelled() {
    let bearer = parse_token_set(br#"{"access_token":"a","expires_in":3600,"token_type":"bEaReR"}"#)
        .expect("the spelling of the type is the issuer's business");
    assert_eq!(bearer.token_type, "bEaReR");
    assert_eq!(bearer.refresh_token, None);
    assert_eq!(bearer.scope, "");

    let outcome = parse_token_set(br#"{"access_token":"a","expires_in":3600,"token_type":"mac"}"#);
    assert_eq!(outcome, Err(OAuthError::InvalidResponse));
}

#[test]
fn a_null_field_is_absent_and_an_empty_one_is_wrong() {
    let token =
        parse_token_set(br#"{"access_token":"a","refresh_token":null,"expires_in":3600,"token_type":"Bearer"}"#)
            .expect("a grant without a refresh token is a grant");
    assert_eq!(token.refresh_token, None);

    let outcome =
        parse_token_set(br#"{"access_token":"a","refresh_token":"","expires_in":3600,"token_type":"Bearer"}"#);
    assert_eq!(outcome, Err(OAuthError::InvalidResponse));
}

#[test]
fn a_duration_that_is_not_a_whole_number_is_not_a_duration() {
    for body in [
        &br#"{"access_token":"a","expires_in":"3600","token_type":"Bearer"}"#[..],
        &br#"{"access_token":"a","expires_in":3600.5,"token_type":"Bearer"}"#[..],
        &br#"{"access_token":"a","token_type":"Bearer"}"#[..],
    ] {
        assert_eq!(parse_token_set(body), Err(OAuthError::InvalidResponse));
    }
}

#[test]
fn nothing_that_is_not_an_object_parses_as_a_response() {
    assert_eq!(parse_metadata(b"[]"), Err(OAuthError::InvalidResponse));
    assert_eq!(parse_device_authorization(b"null"), Err(OAuthError::InvalidResponse));
    assert_eq!(parse_token_set(b"\"token\""), Err(OAuthError::InvalidResponse));
    assert_eq!(parse_token_set(b"not json at all"), Err(OAuthError::InvalidResponse));
    assert_eq!(rejection(b"42"), OAuthError::RequestFailed);
}

#[test]
fn a_refusal_is_read_for_the_one_thing_the_flow_acts_on() {
    assert_eq!(
        rejection(br#"{"error":"authorization_pending"}"#),
        OAuthError::AuthorizationPending
    );
    assert_eq!(rejection(br#"{"error":"slow_down"}"#), OAuthError::SlowDown);
    assert_eq!(rejection(br#"{"error":"access_denied"}"#), OAuthError::AccessDenied);
    assert_eq!(rejection(br#"{"error":"expired_token"}"#), OAuthError::ExpiredToken);
    assert_eq!(rejection(br#"{"error":"invalid_client"}"#), OAuthError::InvalidClient);
    assert_eq!(rejection(br#"{"error":"invalid_grant"}"#), OAuthError::InvalidGrant);
    assert_eq!(rejection(br#"{"error":"invalid_request"}"#), OAuthError::RequestFailed);
    assert_eq!(rejection(br#"{"error":42}"#), OAuthError::RequestFailed);
    assert_eq!(rejection(br#"{}"#), OAuthError::RequestFailed);
}

#[test]
fn a_revocation_names_which_token_it_means() {
    assert_eq!(TokenTypeHint::AccessToken.as_form_value(), "access_token");
    assert_eq!(TokenTypeHint::RefreshToken.as_form_value(), "refresh_token");
}
