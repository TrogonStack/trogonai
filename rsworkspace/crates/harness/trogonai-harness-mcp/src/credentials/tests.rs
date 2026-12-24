use super::*;

fn credentials() -> Credentials {
    Credentials {
        endpoint: String::from("https://mcp.example/a"),
        resource: String::from("https://mcp.example/"),
        issuer: String::from("https://issuer.example"),
        client_id: Some(String::from("client")),
        client_secret: None,
        access_token: Credential::new("token").expect("a non-empty token"),
        refresh_token: None,
        scope: String::from("read"),
        token_type: String::from("Bearer"),
        token_endpoint_auth_method: String::from("none"),
        expires_at_ms: 100_000,
        authorization_endpoint: Some(String::from("https://issuer.example/authorize")),
        token_endpoint: String::from("https://issuer.example/token"),
        revocation_endpoint: None,
    }
}

#[test]
fn a_token_is_renewed_a_minute_before_it_would_expire_mid_request() {
    let credentials = credentials();
    assert!(!credentials.needs_refresh(39_999));
    assert!(credentials.needs_refresh(40_000));
    assert!(credentials.needs_refresh(100_000));
}

#[test]
fn a_token_that_expired_before_the_epoch_of_the_skew_is_still_expired() {
    let mut credentials = credentials();
    credentials.expires_at_ms = i64::MIN;
    assert!(credentials.needs_refresh(i64::MIN));
}

#[test]
fn a_token_travels_as_the_header_it_is_sent_in() {
    assert_eq!(credentials().bearer_header(), "Bearer token");
}

#[test]
fn a_credential_says_its_size_and_none_of_its_bytes() {
    let rendered = format!("{:?}", credentials());
    assert!(rendered.contains("Credential(5 bytes redacted)"));
    assert!(!rendered.contains("\"token\""));
}

#[test]
fn a_verifier_and_its_challenge_are_derived_from_the_entropy_they_were_given() {
    let entropy = [0u8; 48];
    let pkce = generate_pkce(&entropy);
    assert_eq!(pkce.verifier.len(), 64);
    assert_eq!(pkce.challenge.len(), 43);
    assert_eq!(pkce.verifier.expose_text(), "A".repeat(64));
    assert_eq!(generate_pkce(&entropy).challenge, pkce.challenge);
}

#[test]
fn different_entropy_is_a_different_pair() {
    let mut entropy = [0u8; 48];
    entropy[47] = 1;
    let pkce = generate_pkce(&entropy);
    assert_ne!(pkce.verifier.expose_text(), "A".repeat(64));
    assert_ne!(pkce.challenge, generate_pkce(&[0u8; 48]).challenge);
}

#[test]
fn a_redirect_carries_the_code_and_the_state_that_asked_for_it() {
    let response = parse_authorization_redirect("http://127.0.0.1:7777/cb?code=abc&state=xyz")
        .expect("a redirect with both parameters");
    assert_eq!(response.code.expose(), b"abc");
    assert_eq!(response.state.expose(), b"xyz");
    assert_eq!(response.issuer, None);
}

#[test]
fn what_the_browser_never_sends_is_not_read_as_a_parameter() {
    let response = parse_authorization_redirect("http://127.0.0.1:7777/cb?code=abc&state=xyz#state=other")
        .expect("a redirect with a fragment");
    assert_eq!(response.state.expose(), b"xyz");
}

#[test]
fn an_escaped_parameter_is_read_as_what_it_escapes() {
    let response =
        parse_authorization_redirect("http://127.0.0.1:7777/cb?code=a%2Fb+c&state=s&iss=https%3A%2F%2Fissuer.example")
            .expect("a redirect with escapes");
    assert_eq!(response.code.expose(), b"a/b c");
    assert_eq!(response.issuer.as_deref(), Some("https://issuer.example"));
}

#[test]
fn what_is_not_a_redirect_is_refused() {
    assert_eq!(
        parse_authorization_redirect("http://127.0.0.1:7777/cb"),
        Err(RedirectError::NotARedirect)
    );
    assert_eq!(
        parse_authorization_redirect("http://127.0.0.1:7777/cb?state=s"),
        Err(RedirectError::MissingParameter)
    );
    assert_eq!(
        parse_authorization_redirect("http://127.0.0.1:7777/cb?code=a&state=s&iss=%zz"),
        Err(RedirectError::MalformedEscape)
    );
    assert_eq!(
        parse_authorization_redirect("http://127.0.0.1:7777/cb?code=a&state=s&iss=%2"),
        Err(RedirectError::MalformedEscape)
    );
}

#[test]
fn a_redirect_answering_the_request_that_started_it_is_accepted() {
    let response = parse_authorization_redirect("http://127.0.0.1:7777/cb?code=a&state=s").expect("a redirect");
    assert_eq!(
        validate_authorization_response(b"s", "https://issuer.example", false, &response),
        Ok(())
    );
}

#[test]
fn a_redirect_answering_somebody_elses_request_is_refused() {
    let response = parse_authorization_redirect("http://127.0.0.1:7777/cb?code=a&state=other").expect("a redirect");
    assert_eq!(
        validate_authorization_response(b"s", "https://issuer.example", false, &response),
        Err(AuthorizationResponseError::StateMismatch)
    );
}

#[test]
fn an_issuer_that_promised_to_name_itself_and_did_not_is_refused() {
    let response = parse_authorization_redirect("http://127.0.0.1:7777/cb?code=a&state=s").expect("a redirect");
    assert_eq!(
        validate_authorization_response(b"s", "https://issuer.example", true, &response),
        Err(AuthorizationResponseError::IssuerMissing)
    );
    assert_eq!(
        validate_authorization_response(b"s", "https://issuer.example", false, &response),
        Ok(())
    );
}

#[test]
fn an_issuer_other_than_the_one_asked_for_is_refused_whether_or_not_it_promised() {
    let response =
        parse_authorization_redirect("http://127.0.0.1:7777/cb?code=a&state=s&iss=https%3A%2F%2Felsewhere.example")
            .expect("a redirect");
    for required in [false, true] {
        assert_eq!(
            validate_authorization_response(b"s", "https://issuer.example", required, &response),
            Err(AuthorizationResponseError::IssuerMismatch)
        );
    }
}
