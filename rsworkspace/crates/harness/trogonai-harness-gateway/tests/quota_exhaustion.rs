//! Direct protocol mappings share the structured quota classification.
use trogonai_harness_contracts::ProviderError;
use trogonai_harness_gateway::openai_codex::classify_failure;
use trogonai_harness_gateway::provider_error_for_failure;
use trogonai_harness_types::HttpStatus;

#[test]
fn direct_rate_limit_mapping_keeps_quota_distinct_from_pacing() {
    assert!(matches!(
        provider_error_for_failure(
            classify_failure(HttpStatus::new(429)),
            ProviderError::QUOTA_EXHAUSTED_BODY.into()
        ),
        ProviderError::QuotaExhausted
    ));
    for body in [
        "",
        "{",
        "insufficient_quota",
        r#"{"error":{"code":"rate_limit_exceeded"}}"#,
    ] {
        assert!(matches!(
            provider_error_for_failure(classify_failure(HttpStatus::new(429)), body.into()),
            ProviderError::RateLimited { .. }
        ));
    }
    assert!(matches!(
        provider_error_for_failure(
            classify_failure(HttpStatus::new(403)),
            ProviderError::QUOTA_EXHAUSTED_BODY.into()
        ),
        ProviderError::Unauthorized(_)
    ));
}
