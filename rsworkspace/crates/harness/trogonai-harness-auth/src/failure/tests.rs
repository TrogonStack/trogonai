use super::*;

#[test]
fn a_refusal_names_the_credential_it_refused_and_the_status_it_came_with() {
    let snapshot = FailureSnapshot::from_http(HttpStatus::new(401), Some(CredentialSource::AiGatewayApiKey))
        .expect("a refusal about a credential");

    assert_eq!(snapshot.reason(), FailureReason::HttpUnauthorized);
    assert_eq!(
        snapshot.render_text(),
        "AI_GATEWAY_API_KEY authentication failed · HTTP 401"
    );
}

#[test]
fn a_response_that_is_not_a_refusal_is_not_a_credential_that_stopped_answering() {
    assert_eq!(
        FailureSnapshot::from_http(HttpStatus::new(403), Some(CredentialSource::TrogonaiLogin)),
        None
    );
    assert_eq!(
        FailureSnapshot::from_http(HttpStatus::new(500), Some(CredentialSource::TrogonaiLogin)),
        None
    );
}

#[test]
fn a_refusal_arriving_with_nothing_signed_in_blames_no_credential() {
    assert_eq!(FailureSnapshot::from_http(HttpStatus::new(401), None), None);
}

#[test]
fn a_renewal_that_produced_no_token_is_reported_without_a_status() {
    let snapshot = FailureSnapshot::refresh_failed(CredentialSource::TrogonaiLogin);

    assert_eq!(snapshot.http_status(), None);
    assert_eq!(snapshot.render_text(), "trogonai-agent login credential refresh failed");
    assert_eq!(
        snapshot.render_json(),
        r#"{"source":"trogonai-agent login","reason":"credential_refresh_failed"}"#
    );
}

#[test]
fn the_reported_facts_are_the_source_the_reason_and_the_status_and_nothing_else() {
    let snapshot = FailureSnapshot::from_http(HttpStatus::new(401), Some(CredentialSource::TrogonaiLogin))
        .expect("a refusal about a credential");

    assert_eq!(
        snapshot.render_json(),
        r#"{"source":"trogonai-agent login","reason":"http_unauthorized","http_status":401}"#
    );
}
