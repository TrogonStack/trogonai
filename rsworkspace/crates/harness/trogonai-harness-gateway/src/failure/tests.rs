use super::*;

const DEFAULT_ROUTE_SIZE_REFUSAL: &str = concat!(
    r#"{"error":{"message":"Bad Request","type":"AI_APICallError","param":{"statusCode":400}},"#,
    r#""providerMetadata":{"gateway":{"routing":{"resolvedProvider":"anthropic","modelAttemptCount":1,"#,
    r#""modelAttempts":[{"canonicalSlug":"anthropic/claude-haiku-4.5","success":false,"providerAttempts":["#,
    r#"{"provider":"anthropic","success":false,"error":"Payload Too Large","statusCode":413},"#,
    r#"{"provider":"bedrock","success":false,"error":"Input is too long.","statusCode":400},"#,
    r#"{"provider":"vertexAnthropic","success":false,"error":"Bad Request","statusCode":400}]}]}}}}"#,
);

const SCHEMA_REFUSAL: &str =
    r#"{"error":{"message":"Invalid request","param":"prompt.0.content","expected":"array","received":"string"}}"#;

#[test]
fn a_schema_refusal_is_read_alongside_the_shape_that_caused_it() {
    let diagnostics = FailureDiagnostics::collect("{\"prompt\":[{\"role\":\"user\"}]}", Some(SCHEMA_REFUSAL));

    let schema = diagnostics.schema().expect("a named field");
    assert!(schema.contains("prompt.0.content"), "{schema}");
    assert!(diagnostics.request_shape().contains(" prompt_count=1"));
}

#[test]
fn a_refusal_about_no_field_in_particular_leaves_the_shape_on_its_own() {
    let diagnostics = FailureDiagnostics::collect("{}", Some(r#"{"error":{"message":"insufficient credit"}}"#));

    assert_eq!(diagnostics.schema(), None);
    assert_eq!(diagnostics.request_shape(), "bytes=2 prompt=missing");
}

#[test]
fn a_failure_with_no_answer_at_all_still_describes_the_request() {
    let diagnostics = FailureDiagnostics::collect("{}", None);

    assert_eq!(diagnostics.schema(), None);
    assert_eq!(diagnostics.request_shape(), "bytes=2 prompt=missing");
}

#[test]
fn a_provider_413_behind_a_gateway_fallback_reports_a_size_rejection() {
    let vertex_only = concat!(
        r#"{"error":{"message":"Bad Request","type":"AI_APICallError"},"#,
        r#""providerMetadata":{"gateway":{"routing":{"modelAttempts":[{"providerAttempts":["#,
        r#"{"provider":"vertexAnthropic","success":false,"error":"Bad Request","statusCode":400}]}]}}}}"#,
    );
    let bedrock_only = concat!(
        r#"{"error":{"message":"Input is too long."},"#,
        r#""providerMetadata":{"gateway":{"routing":{"modelAttempts":[{"providerAttempts":["#,
        r#"{"provider":"bedrock","success":false,"error":"Input is too long.","statusCode":400}]}]}}}}"#,
    );
    let quoted_status = r#"{"providerMetadata":{"gateway":{"routing":{"modelAttempts":[{"providerAttempts":[{"statusCode":"413"}]}]}}}}"#;

    assert!(provider_rejected_request_size(DEFAULT_ROUTE_SIZE_REFUSAL));
    assert!(!provider_rejected_request_size(vertex_only));
    assert!(!provider_rejected_request_size(bedrock_only));
    assert!(!provider_rejected_request_size("AI_APICallError: Bad Request"));
    assert!(!provider_rejected_request_size(quoted_status));
    assert!(!provider_rejected_request_size(r#"{"providerMetadata":[]}"#));
}

#[test]
fn an_error_body_past_the_read_limit_is_not_read_as_a_size_rejection() {
    let padded = format!("{}{}", DEFAULT_ROUTE_SIZE_REFUSAL, " ".repeat(MAX_ERROR_BODY_BYTES));

    assert!(!provider_rejected_request_size(&padded));
}
