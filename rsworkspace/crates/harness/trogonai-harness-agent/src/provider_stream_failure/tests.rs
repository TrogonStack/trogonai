use super::*;

#[test]
fn only_transient_provider_failures_may_be_retried() {
    for kind in [
        ProviderStreamFailureKind::RateLimited,
        ProviderStreamFailureKind::ServerError,
        ProviderStreamFailureKind::BadGateway,
        ProviderStreamFailureKind::Unavailable,
        ProviderStreamFailureKind::GatewayTimeout,
    ] {
        assert!(is_retryable_model_failure(kind));
    }
    for kind in [
        ProviderStreamFailureKind::InvalidRequest,
        ProviderStreamFailureKind::Unauthorized,
        ProviderStreamFailureKind::Forbidden,
        ProviderStreamFailureKind::RequestTooLarge,
        ProviderStreamFailureKind::ProviderError,
    ] {
        assert!(!is_retryable_model_failure(kind));
    }
}

#[test]
fn each_failure_kind_maps_to_the_status_the_contract_reports() {
    assert_eq!(
        failure_http_status(ProviderStreamFailureKind::InvalidRequest).code(),
        400
    );
    assert_eq!(failure_http_status(ProviderStreamFailureKind::RateLimited).code(), 429);
    assert_eq!(
        failure_http_status(ProviderStreamFailureKind::ProviderError).code(),
        502
    );
}

#[test]
fn context_overflow_recovery_is_typed_safe_and_bounded() {
    let context_failure = (
        ProviderStreamFailureKind::InvalidRequest,
        Some("AI_APICallError: input exceeds the context window"),
    );
    let unrelated_failure = (ProviderStreamFailureKind::InvalidRequest, Some("invalid tool schema"));
    let grok_prompt_overflow = (
        ProviderStreamFailureKind::InvalidRequest,
        Some("This model's maximum prompt length is 1000000 but the request contains 1003383 tokens."),
    );
    let anthropic_prompt_overflow = (
        ProviderStreamFailureKind::InvalidRequest,
        Some("AI_APICallError: prompt is too long: 1077372 tokens > 1000000 maximum"),
    );
    let request_too_large = (ProviderStreamFailureKind::RequestTooLarge, None);
    let cases = [
        (context_failure, true, true, true, false, true),
        (grok_prompt_overflow, true, true, true, false, true),
        (anthropic_prompt_overflow, true, true, true, false, true),
        (anthropic_prompt_overflow, true, false, true, false, false),
        (request_too_large, true, true, true, false, true),
        (unrelated_failure, true, true, true, false, false),
        (context_failure, false, true, true, false, false),
        (context_failure, true, false, true, false, false),
        (context_failure, true, true, false, false, false),
        (context_failure, true, true, true, true, false),
        (request_too_large, true, false, true, false, false),
    ];
    for (failure, compactable, replay_safe, recovery_available, cancelled, expected) in cases {
        assert_eq!(
            should_recover_context_overflow(
                failure.0,
                failure.1,
                compactable,
                replay_safe,
                recovery_available,
                cancelled
            ),
            expected
        );
    }
}
