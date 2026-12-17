use super::*;

#[test]
fn terminal_distinguishes_uncertain_delivery_from_a_malformed_response() {
    let code = ProviderError::WIT_OUTCOME_UNKNOWN;
    let error = error_from_wit(wit::ProviderError::Malformed(code.into()));
    assert!(matches!(error, ProviderError::OutcomeUnknown(_)));
    assert!(!error.is_retryable());

    let escaped = ProviderError::encode_wit_malformed(code.into());
    let error = error_from_wit(wit::ProviderError::Malformed(escaped));
    assert!(matches!(error, ProviderError::Malformed(detail) if detail == code));
}
