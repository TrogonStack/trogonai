use super::*;

#[test]
fn a_rate_limit_maps_to_rate_limited() {
    assert_eq!(failure_kind(HttpStatus::new(429)), StreamFailureKind::RateLimited);
}

#[test]
fn an_unlisted_status_maps_to_provider_error() {
    assert_eq!(failure_kind(HttpStatus::new(418)), StreamFailureKind::ProviderError);
}
