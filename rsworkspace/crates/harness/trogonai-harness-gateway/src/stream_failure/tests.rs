use trogonai_harness_contracts::provider::ProviderError;

use super::*;
use crate::direct_responses_stream::provider_error_for_response;
use crate::retry::settle_missing_model;
use crate::{error_message, recovery_diagnostic};

#[test]
fn a_rate_limit_maps_to_rate_limited() {
    assert_eq!(failure_kind(HttpStatus::new(429)), StreamFailureKind::RateLimited);
}

#[test]
fn an_unlisted_status_maps_to_provider_error() {
    assert_eq!(failure_kind(HttpStatus::new(418)), StreamFailureKind::ProviderError);
}

#[test]
fn access_denials_take_precedence_over_missing_model_codes() {
    for status in [HttpStatus::new(401), HttpStatus::new(403)] {
        for body in [
            r#"{"code":"model_not_found"}"#,
            r#"{"error":{"code":"model_not_found"}}"#,
        ] {
            assert_eq!(refusal_kind(status, body), failure_kind(status));
        }
    }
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

#[test]
fn a_missing_route_or_unprocessable_request_is_not_retried_as_a_bad_gateway() {
    for code in [404, 422] {
        let error = provider_error_for_response(HttpStatus::new(code), "no such model");
        assert!(matches!(error, ProviderError::BadRequest(_)), "{code}: {error:?}");
        assert!(!error.is_retryable());
    }
}

#[test]
fn a_missing_model_is_found_wherever_a_gateway_nests_it() {
    for body in [
        r#"{"code":"model_not_found"}"#,
        r#"{"error":{"type":"model_not_found"}}"#,
        r#"{"error":{"code":"upstream_error","error":{"code":"model_not_found"}}}"#,
        r#"{"providerError":{"code":"model_not_found"}}"#,
    ] {
        assert_eq!(
            refusal_kind(HttpStatus::new(502), body),
            StreamFailureKind::InvalidRequest,
            "{body}"
        );
    }
}

#[test]
fn a_rendered_missing_model_refusal_is_settled_as_a_bad_request() {
    let status = HttpStatus::new(502);
    for body in [
        r#"{"error":{"code":"model_not_found","message":"unknown model"}}"#,
        r#"{"providerError":{"code":"upstream_error","error":{"code":"model_not_found"}}}"#,
        r#"{"error":{"code":"upstream_error"},"providerError":{"code":"model_not_found"}}"#,
        r#"{"error":{"code":"upstream_error","error":{"code":"model_not_found"}}}"#,
        r#"{"error":{"type":"model_not_found"}}"#,
        r#"{"error":{"code":"model_not_found"}}"#,
        r#"{"error":{"code":"model_not_found","provider":"azure","message":"unknown model"}}"#,
        r#"{"code":"model_not_found"}"#,
    ] {
        for message in [
            body.to_owned(),
            error_message(status, body),
            recovery_diagnostic(status, body),
        ] {
            let error = settle_missing_model(ProviderError::Upstream {
                status: 502,
                message: message.clone(),
            });
            assert!(
                matches!(&error, ProviderError::BadRequest(detail) if *detail == message),
                "{message}: {error:?}"
            );
        }
    }
}

#[test]
fn prose_that_mentions_a_missing_model_keeps_its_retry() {
    let status = HttpStatus::new(503);
    for body in [
        "model_not_found",
        r#"{"error":{"message":"model_not_found: temporarily unavailable"}}"#,
        r#"{"error":{"message":"model_not_found","provider":"azure"}}"#,
        r#"{"error":{"message":"Provider: azure · model_not_found: busy"}}"#,
        r#"{"error":{"param":{"name":"model_not_found"}}}"#,
        r#"{"error":{"message":"model_not_found_cache is warming"}}"#,
        r#"{"error":{"code":"upstream_error","message":"model_not_found"}}"#,
        r#"{"error":{"message":"busy · model_not_found: x"}}"#,
    ] {
        for message in [error_message(status, body), recovery_diagnostic(status, body)] {
            let error = settle_missing_model(ProviderError::Upstream { status: 503, message });
            assert!(matches!(error, ProviderError::Upstream { status: 503, .. }), "{body}");
        }
    }
    let denied = settle_missing_model(ProviderError::Upstream {
        status: 403,
        message: r#"{"error":{"code":"model_not_found"}}"#.to_owned(),
    });
    assert!(matches!(denied, ProviderError::Upstream { status: 403, .. }));
}

#[test]
fn an_oversized_request_is_read_from_its_structured_code() {
    let body = r#"{"type":"error","error":{"type":"request_too_large","message":"Request exceeds the maximum size"}}"#;
    assert!(names_oversized_request(body));
    assert!(names_oversized_request(&error_message(HttpStatus::new(413), body)));
    assert!(!names_oversized_request("request_too_large"));
    assert!(!names_oversized_request(&error_message(
        HttpStatus::new(503),
        r#"{"error":{"message":"request_too_large: retry later"}}"#,
    )));
}
