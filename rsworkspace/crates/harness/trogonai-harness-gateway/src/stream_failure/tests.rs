use super::*;

#[test]
fn a_rate_limit_maps_to_rate_limited() {
    assert_eq!(failure_kind(HttpStatus::new(429)), StreamFailureKind::RateLimited);
}

#[test]
fn an_unlisted_status_maps_to_provider_error() {
    assert_eq!(failure_kind(HttpStatus::new(418)), StreamFailureKind::ProviderError);
}

#[test]
fn a_bad_gateway_naming_a_missing_model_is_not_retried() {
    let body = r#"{"error":{"message":"unknown model","code":"model_not_found"}}"#;
    assert_eq!(
        refusal_kind(HttpStatus::new(502), body),
        StreamFailureKind::InvalidRequest
    );
}

#[test]
fn a_bad_gateway_with_another_body_stays_a_bad_gateway() {
    assert_eq!(
        refusal_kind(HttpStatus::new(502), r#"{"error":{"code":"upstream_error"}}"#),
        StreamFailureKind::BadGateway
    );
    assert_eq!(
        refusal_kind(HttpStatus::new(502), "<html>"),
        StreamFailureKind::BadGateway
    );
}
