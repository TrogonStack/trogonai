use super::*;

fn status(code: u16) -> HttpStatus {
    HttpStatus::new(code)
}

#[test]
fn a_refusal_names_the_provider_it_refused() {
    let detail = r#"{"error":{"code":"RestrictedProvidersError","message":"demo account is restricted from provider wafer","provider":"wafer"}}"#;
    assert_eq!(
        error_message(status(403), detail),
        "API access denied · HTTP 403 · Provider: wafer · RestrictedProvidersError: demo account is restricted from provider wafer"
    );
}

#[test]
fn a_provider_named_only_in_prose_is_still_named() {
    let detail = r#"{"error":{"message":"Your team has restricted access to this provider. Contact the owner of the account for more details. Providers considered: wafer","type":"no_providers_available","param":{"name":"RestrictedProvidersError","message":"Your team has restricted access to this provider. Contact the owner of the account for more details. Providers considered: wafer"}},"providerMetadata":{"gateway":{"routing":{}}}}"#;
    assert_eq!(
        error_message(status(403), detail),
        "API access denied · HTTP 403 · Provider: wafer · no_providers_available: Your team has restricted access to this provider. Contact the owner of the account for more details. Providers considered: wafer"
    );
}

#[test]
fn a_setup_failure_reads_as_the_instruction_it_is() {
    assert_eq!(
        error_message(
            status(401),
            r#"{"error":{"code":"api_key_required","message":"Set AI_GATEWAY_API_KEY to use this endpoint."}}"#
        ),
        "API access denied · HTTP 401 · api_key_required: Set AI_GATEWAY_API_KEY to use this endpoint."
    );
    assert_eq!(
        error_message(
            status(403),
            r#"{"error":{"code":"credit_card_required","message":"Buy credits to use AI Gateway."}}"#
        ),
        "API access denied · HTTP 403 · credit_card_required: Buy credits to use AI Gateway."
    );
}

#[test]
fn a_key_echoed_back_in_the_body_never_reaches_the_caller() {
    let secret = "abcdefghijklmnop";

    let structured = error_message(
        status(503),
        r#"{"error":{"code":"provider_error","message":"AI_GATEWAY_API_KEY=abcdefghijklmnop"}}"#,
    );
    assert_eq!(
        structured,
        "API request failed · HTTP 503 · provider_error: AI_GATEWAY_API_KEY=[redacted]"
    );
    assert!(!structured.contains(secret));

    let fallback = error_message(status(503), "API_KEY=abcdefghijklmnop");
    assert_eq!(fallback, "HTTP 503: API_KEY=[redacted]");
    assert!(
        !fallback.contains(secret),
        "a body trogonai could not parse is the one most likely to be echoing the request back"
    );
}

#[test]
fn a_retry_policy_is_told_the_identity_without_the_headline() {
    let detail = r#"{"error":{"code":"no_available_providers","message":"No providers are currently available","provider":"wafer"}}"#;
    assert_eq!(
        recovery_diagnostic(status(503), detail),
        "HTTP 503 · Provider: wafer · no_available_providers: No providers are currently available"
    );
}

#[test]
fn a_body_that_says_nothing_leaves_only_the_status() {
    assert_eq!(error_message(status(500), ""), "HTTP 500");
    assert_eq!(recovery_diagnostic(status(500), ""), "HTTP 500");
}

#[test]
fn a_code_that_repeats_the_message_is_written_once() {
    assert_eq!(
        recovery_diagnostic(
            status(400),
            r#"{"error":{"code":"bad request","message":"bad request"}}"#
        ),
        "HTTP 400 · bad request"
    );
}

#[test]
fn a_path_spelled_as_segments_reads_as_one_dotted_field() {
    let detail =
        r#"{"error":{"message":"Invalid input: expected string, received array","param":["prompt",0,"content"]}}"#;
    assert_eq!(
        schema_diagnostic(detail).as_deref(),
        Some("path=prompt.0.content expected=string received=array")
    );
}

#[test]
fn a_path_spelled_as_issue_objects_reads_the_same_way() {
    let detail = r#"{"error":{"message":"Invalid input: expected string, received array","param":[{"expected":"string","code":"invalid_type","path":["prompt",0,"content"],"message":"Invalid input: expected string, received array"}],"type":"invalid_request_error"}}"#;
    assert_eq!(
        schema_diagnostic(detail).as_deref(),
        Some("path=prompt.0.content expected=string received=array")
    );
}

#[test]
fn a_failure_that_is_not_about_a_field_answers_nothing() {
    let detail = r#"{"error":{"message":"Your team has restricted access to this provider. Providers considered: wafer","type":"no_providers_available","param":{"name":"RestrictedProvidersError","message":"Your team has restricted access to this provider. Providers considered: wafer"}}}"#;
    assert_eq!(schema_diagnostic(detail), None);
    assert_eq!(schema_diagnostic(""), None);
    assert_eq!(schema_diagnostic("not json at all"), None);
    assert_eq!(schema_diagnostic(r#"{"ok":true}"#), None);
}

#[test]
fn a_field_name_carrying_punctuation_cannot_break_the_key_value_shape() {
    let detail = r#"{"error":{"expected":"string","param":"user name=x"}}"#;
    assert_eq!(
        schema_diagnostic(detail).as_deref(),
        Some("path=user_name_x expected=string")
    );
}

#[test]
fn a_run_of_punctuation_collapses_to_one_underscore() {
    let detail = r#"{"error":{"expected":"string","param":"!!!"}}"#;
    assert_eq!(schema_diagnostic(detail).as_deref(), Some("path=_ expected=string"));
}

#[test]
fn a_name_that_survives_nothing_is_named_unknown() {
    let mut out = String::new();
    push_safe_token(&mut out, "");
    assert_eq!(out, "unknown", "an empty value reads as a key nobody answered");
}

#[test]
fn a_segment_that_is_not_a_name_is_named_by_its_kind() {
    let detail = r#"{"error":{"expected":"string","param":["a",true,null,1.5,["x"]]}}"#;
    assert_eq!(
        schema_diagnostic(detail).as_deref(),
        Some("path=a.bool.null.number.array expected=string")
    );
}

#[test]
fn an_issue_object_with_no_path_is_named_by_its_kind() {
    let detail = r#"{"error":{"expected":"string","param":[{"code":"invalid_type"}]}}"#;
    assert_eq!(
        schema_diagnostic(detail).as_deref(),
        Some("path=object expected=string")
    );
}

#[test]
fn a_quoted_kind_in_prose_is_read_without_its_quotes() {
    let detail = r#"{"error":{"message":"expected 'string', received `array`","param":"field"}}"#;
    assert_eq!(
        schema_diagnostic(detail).as_deref(),
        Some("path=field expected=string received=array")
    );
}
