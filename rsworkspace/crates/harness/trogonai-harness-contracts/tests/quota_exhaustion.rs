//! Quota classification uses a structured provider code under HTTP 429 only.
use trogonai_harness_contracts::ProviderError;

#[test]
fn structured_quota_shapes_do_not_spend_another_attempt() {
    let bodies = [
        r#"{"code":"insufficient_quota"}"#,
        r#"{"error":{"type":"insufficient_quota"}}"#,
        r#"{"providerError":{"code":"insufficient_quota"}}"#,
        r#"{"providerError":{"type":"insufficient_quota"}}"#,
        r#"{"error":{"type":"error","error":{"type":"insufficient_quota"}}}"#,
    ];
    let missed: Vec<_> = bodies
        .into_iter()
        .filter(|body| {
            !matches!(
                ProviderError::from_upstream(429, (*body).into()),
                ProviderError::QuotaExhausted
            )
        })
        .collect();
    assert!(
        missed.is_empty(),
        "structured quota refusals were retryable: {missed:?}"
    );
}

#[test]
fn explicit_error_codes_keep_authority_over_nested_quota_words() {
    for body in [
        r#"{"code":"rate_limit_exceeded","error":{"code":"insufficient_quota"}}"#,
        r#"{"error":{"code":"rate_limit_exceeded","error":{"code":"insufficient_quota"}}}"#,
        r#"{"error":{"type":"rate_limit_exceeded","error":{"type":"insufficient_quota"}}}"#,
        r#"{"error":{"message":"insufficient_quota"}}"#,
        r#"{"error":{"type":42}}"#,
    ] {
        assert!(
            matches!(
                ProviderError::from_upstream(429, body.into()),
                ProviderError::Upstream { .. }
            ),
            "{body}"
        );
    }
}

#[test]
fn quota_code_requires_the_structured_error_and_429() {
    assert!(matches!(
        ProviderError::from_upstream(429, ProviderError::QUOTA_EXHAUSTED_BODY.into()),
        ProviderError::QuotaExhausted
    ));
    assert!(!ProviderError::QuotaExhausted.is_retryable());
    for (status, body) in [
        (403, ProviderError::QUOTA_EXHAUSTED_BODY),
        (429, "insufficient_quota"),
        (429, "{"),
        (429, ""),
        (429, r#"{"error":{"message":"insufficient_quota"}}"#),
        (429, r#"{"error":{"code":"rate_limit_exceeded"}}"#),
    ] {
        assert!(matches!(
            ProviderError::from_upstream(status, body.into()),
            ProviderError::Upstream { .. }
        ));
    }
}
