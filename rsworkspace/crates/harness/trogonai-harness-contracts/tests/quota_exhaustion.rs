//! Quota classification uses a structured provider code under HTTP 429 only.

#![allow(clippy::expect_used)]

use trogonai_harness_contracts::ProviderError;
use trogonai_harness_contracts::provider::names_quota_exhaustion;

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

/// Every refusal shape the providers document as no-wait-clears, checked on
/// the HTTP path and by the classifier an open stream's error event calls.
const DOCUMENTED_QUOTA_BODIES: &[&str] = &[
    // OpenAI error codes for 429s that retrying will not restore.
    r#"{"error":{"type":"insufficient_quota","code":"insufficient_quota"}}"#,
    r#"{"error":{"type":"insufficient_quota","code":"credit_balance_exhausted"}}"#,
    r#"{"error":{"code":"organization_spend_limit_exceeded"}}"#,
    r#"{"error":{"code":"project_spend_limit_exceeded"}}"#,
    r#"{"error":{"code":"api_key_spend_limit_exceeded"}}"#,
    r#"{"error":{"code":"organization_usage_limit_exceeded"}}"#,
    // Anthropic marks spend caps only with `details.error_code` under a
    // generic `rate_limit_error`.
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"m","details":{"error_code":"enforced_spend_limit_reached"}},"request_id":"req_1"}"#,
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"m","details":{"error_code":"contract_spend_limit_reached"}}}"#,
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"m","details":{"error_code":"linked_organization_spend_limit_reached"}}}"#,
    r#"{"type":"error","error":{"type":"billing_error","message":"m"}}"#,
];

/// Rate limits both providers document as worth waiting out.
const DOCUMENTED_RATE_LIMIT_BODIES: &[&str] = &[
    r#"{"error":{"type":"requests","code":"rate_limit_exceeded"}}"#,
    r#"{"error":{"type":"rate_limit_error","code":"slow_down"}}"#,
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"m"}}"#,
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"m","details":{"error_code":"ramp_limit_exceeded"}}}"#,
];

fn object(body: &str) -> serde_json::Map<String, serde_json::Value> {
    serde_json::from_str(body).expect("fixture is a JSON object")
}

#[test]
fn documented_quota_refusals_end_the_turn_over_http_and_in_a_stream() {
    for body in DOCUMENTED_QUOTA_BODIES {
        assert!(
            matches!(
                ProviderError::from_upstream(429, (*body).into()),
                ProviderError::QuotaExhausted
            ),
            "http: {body}"
        );
        assert!(names_quota_exhaustion(&object(body)), "stream: {body}");
    }
}

#[test]
fn documented_rate_limits_stay_retryable_over_http_and_in_a_stream() {
    for body in DOCUMENTED_RATE_LIMIT_BODIES {
        assert!(
            matches!(
                ProviderError::from_upstream(429, (*body).into()),
                ProviderError::Upstream { .. }
            ),
            "http: {body}"
        );
        assert!(!names_quota_exhaustion(&object(body)), "stream: {body}");
    }
}

#[test]
fn an_empty_balance_named_only_in_prose_is_not_read_as_quota() {
    // Anthropic's docs say never to match message text, and give this refusal
    // no code; it stays the bad request it is sent as.
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#;
    assert!(!names_quota_exhaustion(&object(body)));
}

/// One quota refusal in each place a provider or router puts it, with `code`
/// as a name, as an HTTP status echoed as a string, or missing.
const QUOTA_SHAPES: [&str; 8] = [
    r#"{"type":"insufficient_quota","code":"429"}"#,
    r#"{"type":"insufficient_quota"}"#,
    r#"{"error":{"type":"insufficient_quota","code":"429"}}"#,
    r#"{"error":{"type":"insufficient_quota"}}"#,
    r#"{"providerError":{"type":"insufficient_quota","code":"429"}}"#,
    r#"{"providerError":{"type":"insufficient_quota"}}"#,
    r#"{"code":"429","error":{"type":"insufficient_quota"}}"#,
    r#"{"error":{"code":"429","details":{"error_code":"enforced_spend_limit_reached"}}}"#,
];

#[test]
fn quota_is_read_bare_or_nested_and_past_a_status_code() {
    for body in QUOTA_SHAPES {
        assert!(names_quota_exhaustion(&object(body)), "in a stream: {body}");
        assert!(
            matches!(
                ProviderError::from_upstream(429, body.into()),
                ProviderError::QuotaExhausted
            ),
            "over HTTP: {body}"
        );
    }
}

#[test]
fn a_status_code_beside_a_rate_limit_type_stays_retryable() {
    for body in [
        r#"{"type":"rate_limit_exceeded","code":"429"}"#,
        r#"{"error":{"type":"rate_limit_error","code":"429"}}"#,
        r#"{"code":"429"}"#,
        r#"{"type":"response.failed","error":{"code":"rate_limit_exceeded"}}"#,
    ] {
        assert!(!names_quota_exhaustion(&object(body)), "{body}");
    }
}
