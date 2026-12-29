use futures_util::FutureExt;
use trogonai_harness_types::{HttpStatus, ProviderRouting};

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

fn upstream(status: u16, message: &str) -> wit::ProviderError {
    wit::ProviderError::Upstream(wit::UpstreamError {
        status,
        message: message.to_owned(),
    })
}

#[test]
fn a_model_the_host_does_not_serve_is_not_retried() {
    let rendered = trogonai_harness_gateway::error_message(
        HttpStatus::new(502),
        r#"{"error":{"code":"model_not_found","message":"unknown model"}}"#,
    );
    let missing = error_from_wit(upstream(502, &rendered));
    assert!(matches!(missing, ProviderError::BadRequest(_)), "{missing:?}");

    let unavailable = error_from_wit(upstream(503, "busy"));
    assert!(matches!(unavailable, ProviderError::Upstream { status: 503, .. }));
}

#[test]
fn an_ineligible_premium_model_is_refused_without_asking_the_host() {
    let routing = ProviderRouting::gateway_default();
    let ineligible = ModelId::new("anthropic/model").unwrap();
    let answer = premium_capability_from_host(&ineligible, &routing, || async {
        Err(wit::ProviderError::Unauthorized("unavailable".to_owned()))
    })
    .now_or_never();
    assert!(matches!(answer, Some(Ok(PremiumLatencyCapability::Unsupported))));

    let eligible = ModelId::new("openai/gpt-6-astra").unwrap();
    let answer = premium_capability_from_host(&eligible, &routing, || async { Err(wit::ProviderError::Cancelled) })
        .now_or_never();
    assert!(matches!(answer, Some(Err(ProviderError::Cancelled))));
}
