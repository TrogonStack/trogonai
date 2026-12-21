use super::*;
use crate::number::preserves_lexemes;

#[test]
fn acp_projection_keeps_the_wire_distinctions_from_modern_and_legacy_mcp() {
    let limits = Limits::default();
    let modern = parse_request(
        Wire::ModernMcp,
        concat!(
            r#"{"message":"Profile","requestedSchema":{"$schema":"https://json-schema.org/draft/2020-12/schema","#,
            r#""type":"object","properties":{"name":{"type":"string"}}},"_meta":{"fixture":true}}"#,
        ),
        &limits,
    )
    .expect("a request");
    let projected = project_to_acp_create_params(
        &modern,
        AcpProjectionScope::Session {
            session_id: "session",
            tool_call_id: Some("tool"),
        },
        None,
        None,
        &limits,
    )
    .expect("a projection");
    assert!(projected.contains(r#""mode":"form""#), "{projected}");
    assert!(!projected.contains(r#""$schema""#), "{projected}");
    assert!(projected.contains(r#""_meta":{"fixture":true}"#), "{projected}");

    let legacy_url = parse_request(
        Wire::LegacyMcp202511,
        concat!(
            r#"{"mode":"url","message":"Authorize","#,
            r#""url":"https://example.test/connect","elicitationId":"legacy-id"}"#,
        ),
        &limits,
    )
    .expect("a request");
    assert_eq!(legacy_url.elicitation_id.as_deref(), Some("legacy-id"));

    let with_enum_names = parse_request(
        Wire::LegacyMcp202506,
        concat!(
            r#"{"message":"Choose","requestedSchema":{"type":"object","properties":"#,
            r#"{"choice":{"type":"string","enum":["a"],"enumNames":["A"]}}}}"#,
        ),
        &limits,
    )
    .expect("a request");
    let projected_enum_names = project_to_acp_create_params(
        &with_enum_names,
        AcpProjectionScope::Request(AcpRequestId::String("request")),
        None,
        None,
        &limits,
    )
    .expect("a projection");
    assert!(!projected_enum_names.contains("enumNames"), "{projected_enum_names}");
    assert!(
        projected_enum_names.contains(r#""enum":["a"]"#),
        "{projected_enum_names}"
    );
}

#[test]
fn form_schemas_parse_every_supported_field_kind_and_validate_content() {
    let schema = concat!(
        r#"{"type":"object","title":"Profile","additionalProperties":false,"properties":{"#,
        r#""name":{"type":"string","minLength":2,"maxLength":20,"pattern":"^[A-Za-z]+$"},"#,
        r#""age":{"type":"integer","minimum":18,"maximum":120},"#,
        r#""ratio":{"type":"number","minimum":0,"maximum":1},"#,
        r#""enabled":{"type":"boolean","default":true},"#,
        r#""color":{"type":"string","oneOf":[{"const":"red","title":"Red"},{"const":"blue","title":"Blue"}]},"#,
        r#""tags":{"type":"array","items":{"anyOf":[{"const":"a","title":"A"},{"const":"b","title":"B"}]},"minItems":1}"#,
        r#"},"required":["name","age"]}"#,
    );
    let limits = Limits::default();
    let form = parse_form_schema(Wire::Acp, schema, &limits).expect("a form");
    assert_eq!(form.fields.len(), 6);

    let valid: Value =
        serde_json::from_str(r#"{"name":"Alice","age":42,"ratio":0.5,"enabled":false,"color":"red","tags":["a","b"]}"#)
            .expect("the fixture is JSON");
    assert_eq!(validate_form_content(&form, &valid, &limits), Ok(()));

    let invalid: Value = serde_json::from_str(r#"{"name":"A1","age":17}"#).expect("the fixture is JSON");
    assert_eq!(
        validate_form_content(&form, &invalid, &limits),
        Err(Error::InvalidResponse)
    );
}

#[test]
fn secret_fields_are_rejected_before_a_form_is_published() {
    let limits = Limits::default();
    let schemas = [
        r#"{"type":"object","properties":{"api_key":{"type":"string"}}}"#,
        r#"{"type":"object","properties":{"accessToken":{"type":"string"}}}"#,
        r#"{"type":"object","properties":{"value":{"type":"string","title":"PrivateKey"}}}"#,
    ];
    for schema in schemas {
        assert_eq!(
            parse_form_schema(Wire::ModernMcp, schema, &limits),
            Err(Error::SecretField),
            "{schema}"
        );
    }

    parse_form_schema(
        Wire::ModernMcp,
        concat!(
            r#"{"type":"object","properties":{"value":{"type":"string","description":"#,
            r#""Do not give us your phone number, pin, or other sensitive info"}}}"#,
        ),
        &limits,
    )
    .expect("guidance about secrets is not itself a secret field");
}

#[test]
fn secret_classification_covers_normalized_forms_without_truncation_bypasses() {
    let secret_names = [
        "token",
        "client_secret",
        "paymentCredential",
        "PASSWORD",
        "user-passcode",
        "otp",
        "userPin",
        "api key",
        "APIKey",
        "access.token",
        "privateKey",
        "credit-card",
    ];
    for name in secret_names {
        assert!(is_secret_field(name, None), "{name}");
    }
    assert!(!is_secret_field("shipping_address", Some("Shipping address")));

    let mut long_name = "a".repeat(1536);
    long_name.replace_range(long_name.len() - "AccessToken".len().., "AccessToken");
    assert!(is_secret_field(&long_name, None));

    let mut description = "a".repeat(1500);
    description.replace_range(description.len() - " private key".len().., " private key");
    let schema =
        format!(r#"{{"type":"object","properties":{{"value":{{"type":"string","description":"{description}"}}}}}}"#,);
    parse_form_schema(
        Wire::Acp,
        &schema,
        &Limits {
            max_label_bytes: 2048,
            ..Limits::default()
        },
    )
    .expect("a description is not a field name");
}

#[test]
fn legacy_schemas_are_explicitly_scoped_to_their_negotiated_revision() {
    let limits = Limits::default();
    let legacy_06 = concat!(
        r#"{"message":"Choose","requestedSchema":{"type":"object","properties":"#,
        r#"{"choice":{"type":"string","enum":["a"],"enumNames":["A"]}}}}"#,
    );
    let request_06 = parse_request(Wire::LegacyMcp202506, legacy_06, &limits).expect("a request");
    assert_eq!(request_06.mode, Mode::Form);
    assert_eq!(
        parse_request(
            Wire::LegacyMcp202506,
            r#"{"mode":"form","message":"No explicit mode","requestedSchema":{"type":"object","properties":{}}}"#,
            &limits,
        ),
        Err(Error::UnsupportedMode)
    );
    assert_eq!(
        parse_request(
            Wire::LegacyMcp202506,
            concat!(
                r#"{"message":"No pattern","requestedSchema":{"type":"object","properties":"#,
                r#"{"value":{"type":"string","pattern":"^[a-z]+$"}}}}"#,
            ),
            &limits,
        ),
        Err(Error::UnsupportedSchema)
    );

    let request_11 = parse_request(
        Wire::LegacyMcp202511,
        concat!(
            r#"{"mode":"form","message":"Pattern","requestedSchema":{"type":"object","properties":"#,
            r#"{"value":{"type":"string","pattern":"^[a-z]+$"}}}}"#,
        ),
        &limits,
    )
    .expect("a request");
    assert_eq!(request_11.mode, Mode::Form);

    let request_11_enum_names = parse_request(Wire::LegacyMcp202511, legacy_06, &limits).expect("a request");
    let parsed_11_form = parse_form_schema(
        Wire::LegacyMcp202511,
        request_11_enum_names
            .requested_schema_json
            .as_deref()
            .expect("a form request carries its schema"),
        &limits,
    )
    .expect("a form");
    assert_eq!(parsed_11_form.fields[0].choices[0].title, "A");

    assert_eq!(
        parse_form_schema(
            Wire::Acp,
            r#"{"type":"object","properties":{"choice":{"type":"string","enum":["a"],"enumNames":["A"]}}}"#,
            &limits,
        ),
        Err(Error::UnsupportedSchema)
    );
}

#[test]
fn exact_numeric_constraints_retain_large_integer_and_fractional_lexemes() {
    let limits = Limits::default();
    let form = parse_form_schema(
        Wire::Acp,
        concat!(
            r#"{"type":"object","properties":{"large":{"type":"integer","minimum":9007199254740993,"#,
            r#""maximum":9007199254740995,"default":9007199254740994},"fraction":{"type":"number","#,
            r#""minimum":0.1,"maximum":0.3,"multipleOf":0.1,"default":0.3}},"required":["large","fraction"]}"#,
        ),
        &limits,
    )
    .expect("a form");

    let valid: Value =
        serde_json::from_str(r#"{"large":9007199254740994,"fraction":0.300000000000000000000000000000}"#)
            .expect("the fixture is JSON");
    assert_eq!(validate_form_content(&form, &valid, &limits), Ok(()));

    let rounded_down: Value =
        serde_json::from_str(r#"{"large":9007199254740992,"fraction":0.3}"#).expect("the fixture is JSON");
    assert_eq!(
        validate_form_content(&form, &rounded_down, &limits),
        Err(Error::InvalidResponse)
    );

    // Thirty digits are only told apart from 0.3 by a build that keeps them.
    if preserves_lexemes() {
        let not_multiple: Value =
            serde_json::from_str(r#"{"large":9007199254740994,"fraction":0.300000000000000000000000000001}"#)
                .expect("the fixture is JSON");
        assert_eq!(
            validate_form_content(&form, &not_multiple, &limits),
            Err(Error::InvalidResponse)
        );
    }
}

#[test]
fn url_required_errors_parse_only_on_their_negotiated_wire() {
    let limits = Limits::default();
    let data = concat!(
        r#"{"elicitations":[{"mode":"url","message":"Authorize","#,
        r#""url":"https://example.test/connect","elicitationId":"r-url"}]}"#,
    );
    let required = parse_legacy_url_required(Wire::LegacyMcp202511, data, &limits).expect("one request");
    assert_eq!(required.requests.len(), 1);
    assert_eq!(required.requests[0].elicitation_id.as_deref(), Some("r-url"));
    assert_eq!(
        render_legacy_url_required_requests(&required, &limits),
        Ok(concat!(
            r#"{"r-url":{"method":"elicitation/create","params":{"mode":"url","message":"Authorize","#,
            r#""url":"https://example.test/connect","elicitationId":"r-url"}}}"#,
        )
        .to_owned())
    );
    assert_eq!(
        parse_legacy_url_required(Wire::LegacyMcp202506, data, &limits),
        Err(Error::UnsupportedMode)
    );
    assert_eq!(
        parse_legacy_url_required(
            Wire::LegacyMcp202511,
            r#"{"elicitations":[{"mode":"form","message":"No","requestedSchema":{"type":"object","properties":{}}}]}"#,
            &limits,
        ),
        Err(Error::InvalidRequest)
    );
    assert_eq!(
        parse_legacy_url_required(
            Wire::LegacyMcp202511,
            concat!(
                r#"{"elicitations":[{"mode":"url","message":"One","url":"https://example.test/one","elicitationId":"same"},"#,
                r#"{"mode":"url","message":"Two","url":"https://example.test/two","elicitationId":"same"}]}"#,
            ),
            &limits,
        ),
        Err(Error::InvalidRequest)
    );
}

#[test]
fn ambiguous_schemas_are_rejected_before_interaction() {
    let limits = Limits::default();
    assert_eq!(
        parse_form_schema(
            Wire::Acp,
            r#"{"type":"object","properties":{"color":{"type":"string","enum":["red","red"]}}}"#,
            &limits,
        ),
        Err(Error::InvalidSchema)
    );
    assert_eq!(
        parse_form_schema(
            Wire::Acp,
            r#"{"type":"object","properties":{"name":{"type":"string"}},"required":["name","name"]}"#,
            &limits,
        ),
        Err(Error::InvalidSchema)
    );
    assert_eq!(
        parse_form_schema(
            Wire::Acp,
            r#"{"type":"object","additionalProperties":true,"properties":{}}"#,
            &limits,
        ),
        Err(Error::UnsupportedSchema)
    );
}

#[test]
fn unknown_formats_remain_acp_annotations_but_are_not_widened_onto_mcp() {
    let limits = Limits::default();
    let schema = r#"{"type":"object","properties":{"value":{"type":"string","format":"future-format"}}}"#;
    let acp = parse_form_schema(Wire::Acp, schema, &limits).expect("a form");
    assert_eq!(acp.fields[0].format, Format::Unknown);
    assert_eq!(acp.fields[0].format_name.as_deref(), Some("future-format"));
    assert_eq!(
        parse_form_schema(Wire::ModernMcp, schema, &limits),
        Err(Error::UnsupportedSchema)
    );
}

#[test]
fn known_formats_use_bounded_structural_validation() {
    assert!(valid_format(Format::Email, "user@example.test"));
    assert!(!valid_format(Format::Email, "not-an-email"));
    assert!(valid_format(Format::Date, "2024-02-29"));
    assert!(!valid_format(Format::Date, "2023-02-29"));
    assert!(valid_format(Format::DateTime, "2026-08-02T12:34:56.123-04:00"));
    assert!(!valid_format(Format::DateTime, "2026-08-02T99:34:56Z"));
}

#[test]
fn elicitation_patterns_use_bounded_codepoint_semantics() {
    let limits = Limits::default();
    let valid: Value = serde_json::from_str(r#"{"glyph":"π","space":" "}"#).expect("the fixture is JSON");
    let too_many_codepoints: Value =
        serde_json::from_str(r#"{"glyph":"πa","space":" "}"#).expect("the fixture is JSON");

    for wire in [Wire::ModernMcp, Wire::LegacyMcp202511, Wire::Acp] {
        let form = parse_form_schema(
            wire,
            concat!(
                r#"{"type":"object","properties":{"glyph":{"type":"string","pattern":"^.{1}$"},"#,
                r#""space":{"type":"string","pattern":"^\\s$"}},"required":["glyph","space"]}"#,
            ),
            &limits,
        )
        .expect("a form");
        assert_eq!(validate_form_content(&form, &valid, &limits), Ok(()));
        assert_eq!(
            validate_form_content(&form, &too_many_codepoints, &limits),
            Err(Error::InvalidResponse)
        );
    }

    assert_eq!(
        parse_form_schema(
            Wire::ModernMcp,
            r#"{"type":"object","properties":{"value":{"type":"string","pattern":"(?=x)"}}}"#,
            &limits,
        ),
        Err(Error::InvalidSchema)
    );
    assert_eq!(
        parse_form_schema(
            Wire::ModernMcp,
            r#"{"type":"object","properties":{"value":{"type":"string","pattern":"^a$"}}}"#,
            &Limits {
                max_pattern_states: 1,
                ..Limits::default()
            },
        ),
        Err(Error::LimitExceeded)
    );
}

#[test]
fn duplicate_titled_alternatives_remain_valid_distinct_schema_choices() {
    let schema = parse_form_schema(
        Wire::ModernMcp,
        concat!(
            r#"{"type":"object","properties":{"choice":{"type":"string","oneOf":"#,
            r#"[{"const":"first","title":"Duplicate"},{"const":"second","title":"Duplicate"}]}},"#,
            r#""required":["choice"]}"#,
        ),
        &Limits::default(),
    )
    .expect("a form");
    assert_eq!(schema.fields.len(), 1);
    assert_eq!(schema.fields[0].choices.len(), 2);
    assert_eq!(schema.fields[0].choices[0].title, "Duplicate");
    assert_eq!(schema.fields[0].choices[1].title, "Duplicate");
}

#[test]
fn url_classification_permits_secure_and_loopback_urls_only() {
    let limits = Limits::default();
    assert_eq!(
        classify_url("https://example.test/full/path?state=opaque", &limits),
        Ok("example.test".to_owned())
    );
    assert_eq!(
        classify_url("http://localhost:4321/callback", &limits),
        Ok("localhost".to_owned())
    );
    assert_eq!(classify_url("http://example.test", &limits), Err(Error::InsecureUrl));
    assert_eq!(
        classify_url("https://user@example.test", &limits),
        Err(Error::InvalidUrl)
    );
}

#[test]
fn canonical_responses_discard_ignored_content_and_unknown_fields() {
    let limits = Limits::default();
    let request = parse_request(
        Wire::Acp,
        concat!(
            r#"{"mode":"url","message":"Authorize","#,
            r#""url":"https://example.test/connect","elicitationId":"id"}"#,
        ),
        &limits,
    )
    .expect("a request");
    assert_eq!(
        canonical_response(
            &request,
            r#"{"action":"decline","content":{"ignored":"private"},"future":true}"#,
            &limits,
        ),
        Ok(r#"{"action":"decline"}"#.to_owned())
    );
}

fn completion_identity(elicitation_id: &str) -> LegacyUrlCompletionIdentity<'_> {
    LegacyUrlCompletionIdentity {
        server_name: "server-a",
        elicitation_id,
        runtime_generation: 0,
        connection_generation: 4,
        client_generation: 5,
        catalog_generation: 6,
        auth_generation: 8,
    }
}

fn waiting_binding() -> Binding<'static> {
    Binding {
        server_name: "server-a",
        scope: Scope::Operation(Operation::ToolsCall("authorize")),
        runtime_generation: 0,
        connection_generation: 4,
        client_generation: 5,
        catalog_generation: 6,
        request_generation: 7,
        auth_generation: 8,
        user_identity: None,
        deadline_ms: 100,
    }
}

#[test]
fn legacy_url_completion_notification_classification_validates_the_full_bounded_envelope() {
    let limits = Limits::default();
    let malformed = [
        "null",
        "{}",
        r#"{"method":"notifications/elicitation/complete","params":{"elicitationId":"id"}}"#,
        r#"{"jsonrpc":"1.0","method":"notifications/elicitation/complete","params":{"elicitationId":"id"}}"#,
        r#"{"jsonrpc":2,"method":"notifications/elicitation/complete","params":{"elicitationId":"id"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/elicitation/completed","params":{"elicitationId":"id"}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/elicitation/complete"}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":[]}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":7}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":""}}"#,
    ];
    for json in malformed {
        let value: Value = serde_json::from_str(json).expect("the fixture is JSON");
        assert!(
            classify_legacy_url_completion_notification(&value, &limits).is_none(),
            "{json}"
        );
    }

    let oversized_id = "x".repeat(limits.max_elicitation_id_bytes + 1);
    let oversized = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/elicitation/complete",
        "params": { "elicitationId": oversized_id },
    });
    assert!(classify_legacy_url_completion_notification(&oversized, &limits).is_none());

    let valid = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/elicitation/complete",
        "params": { "elicitationId": "matching-id" },
    });
    let notification =
        classify_legacy_url_completion_notification(&valid, &limits).expect("a well-formed notification is read");
    assert_eq!(notification.elicitation_id, "matching-id");
}

#[test]
fn legacy_url_completion_correlation_requires_every_bound_unique_id() {
    let binding = waiting_binding();
    let ids = ["one", "two"];
    let mut completed = [false, false];

    assert_eq!(
        decide_legacy_url_completion(&binding, &ids, &completed, &completion_identity("one"), 99, true),
        LegacyUrlCompletionTransition::Record {
            index: 0,
            all_complete: false,
        }
    );
    completed[0] = true;

    assert_eq!(
        decide_legacy_url_completion(&binding, &ids, &completed, &completion_identity("one"), 99, true),
        LegacyUrlCompletionTransition::Reject(LegacyUrlCompletionRejection::Duplicate)
    );
    assert_eq!(
        decide_legacy_url_completion(&binding, &ids, &completed, &completion_identity("wrong"), 99, true),
        LegacyUrlCompletionTransition::Reject(LegacyUrlCompletionRejection::UnknownId)
    );

    let mut wrong_generation = completion_identity("two");
    wrong_generation.connection_generation = 9;
    assert_eq!(
        decide_legacy_url_completion(&binding, &ids, &completed, &wrong_generation, 99, true),
        LegacyUrlCompletionTransition::Reject(LegacyUrlCompletionRejection::Binding(Rejection::WrongConnection))
    );

    assert_eq!(
        decide_legacy_url_completion(&binding, &ids, &completed, &completion_identity("two"), 101, true),
        LegacyUrlCompletionTransition::Reject(LegacyUrlCompletionRejection::Binding(Rejection::Late))
    );

    assert_eq!(
        decide_legacy_url_completion(&binding, &ids, &completed, &completion_identity("two"), 99, true),
        LegacyUrlCompletionTransition::Record {
            index: 1,
            all_complete: true,
        }
    );
}

#[test]
fn a_declined_url_is_never_retried_however_the_server_reports_completion() {
    assert_eq!(
        decide_legacy_url_retry(LegacyUrlConsent::Accepted, LegacyUrlCompletionProof::None),
        LegacyUrlRetryDecision::AwaitCompletion
    );
    assert_eq!(
        decide_legacy_url_retry(LegacyUrlConsent::Accepted, LegacyUrlCompletionProof::Notifications),
        LegacyUrlRetryDecision::Retry
    );
    assert_eq!(
        decide_legacy_url_retry(LegacyUrlConsent::Accepted, LegacyUrlCompletionProof::ManualRetry),
        LegacyUrlRetryDecision::Retry
    );
    assert_eq!(
        decide_legacy_url_retry(LegacyUrlConsent::Declined, LegacyUrlCompletionProof::Notifications),
        LegacyUrlRetryDecision::Declined
    );
    assert_eq!(
        decide_legacy_url_retry(LegacyUrlConsent::Cancelled, LegacyUrlCompletionProof::ManualRetry),
        LegacyUrlRetryDecision::Cancelled
    );
}

fn url_request(elicitation_id: &str, raw_params_json: &str) -> Request {
    Request {
        wire: Wire::LegacyMcp202511,
        mode: Mode::Url,
        message: "open this".to_owned(),
        raw_params_json: raw_params_json.to_owned(),
        requested_schema_json: None,
        url: Some("https://example.test/authorize".to_owned()),
        url_host: Some("example.test".to_owned()),
        elicitation_id: Some(elicitation_id.to_owned()),
    }
}

#[test]
fn rendered_url_requests_are_keyed_by_id_and_carry_their_params_through_unchanged() {
    let required = UrlRequired {
        requests: vec![
            url_request("one", r#"{"mode":"url","unknownExtension":true}"#),
            url_request("two\"quoted", r#"{"mode":"url"}"#),
        ],
    };

    let rendered = render_legacy_url_required_requests(&required, &Limits::default()).expect("two requests fit");

    assert_eq!(
        rendered,
        concat!(
            r#"{"one":{"method":"elicitation/create","params":{"mode":"url","unknownExtension":true}},"#,
            r#""two\"quoted":{"method":"elicitation/create","params":{"mode":"url"}}}"#,
        )
    );
    assert_eq!(
        render_legacy_url_required_requests(&UrlRequired::default(), &Limits::default()),
        Ok("{}".to_owned())
    );
}

#[test]
fn rendered_url_requests_stop_at_the_response_budget() {
    let required = UrlRequired {
        requests: vec![url_request("one", r#"{"mode":"url"}"#)],
    };
    let limits = Limits {
        max_response_bytes: 8,
        ..Limits::default()
    };

    assert_eq!(
        render_legacy_url_required_requests(&required, &limits),
        Err(Error::LimitExceeded)
    );
}

fn expected_binding() -> Binding<'static> {
    Binding {
        server_name: "alpha",
        scope: Scope::Operation(Operation::ToolsCall("lookup")),
        runtime_generation: 1,
        connection_generation: 2,
        client_generation: 3,
        catalog_generation: 4,
        request_generation: 5,
        auth_generation: 6,
        user_identity: Some("user-a"),
        deadline_ms: 100,
    }
}

fn matching_answer() -> AnswerBinding<'static> {
    AnswerBinding {
        server_name: "alpha",
        scope: Scope::Operation(Operation::ToolsCall("lookup")),
        runtime_generation: 1,
        connection_generation: 2,
        client_generation: 3,
        catalog_generation: 4,
        request_generation: 5,
        auth_generation: 6,
        user_identity: Some("user-a"),
    }
}

#[test]
fn continuation_decisions_reject_stale_cross_owner_and_duplicate_answers() {
    let expected = expected_binding();
    let answer = matching_answer();

    assert_eq!(
        decide_transition(RequestState::Pending, &expected, &answer, 99, true),
        Transition::Consume
    );
    assert_eq!(
        decide_transition(RequestState::Consumed, &expected, &answer, 99, true),
        Transition::Reject(Rejection::Duplicate)
    );

    let mut wrong = answer;
    wrong.server_name = "beta";
    assert_eq!(
        decide_transition(RequestState::Pending, &expected, &wrong, 99, true),
        Transition::Reject(Rejection::WrongServer)
    );

    wrong = answer;
    wrong.runtime_generation += 1;
    assert_eq!(
        decide_transition(RequestState::Pending, &expected, &wrong, 99, true),
        Transition::Reject(Rejection::WrongRuntime)
    );

    wrong = answer;
    wrong.auth_generation += 1;
    assert_eq!(
        decide_transition(RequestState::Pending, &expected, &wrong, 99, true),
        Transition::Reject(Rejection::ChangedAuth)
    );

    wrong = answer;
    wrong.scope = Scope::Operation(Operation::ResourcesRead("memory://lookup"));
    assert_eq!(
        decide_transition(RequestState::Pending, &expected, &wrong, 99, true),
        Transition::Reject(Rejection::WrongScope)
    );

    assert_eq!(
        decide_transition(RequestState::Pending, &expected, &answer, 101, true),
        Transition::Reject(Rejection::Late)
    );
}

#[test]
fn a_withdrawn_or_retired_question_rejects_before_anything_else_is_checked() {
    let expected = expected_binding();
    let mut answer = matching_answer();
    answer.server_name = "beta";

    for state in [RequestState::Cancelled, RequestState::Retired] {
        assert_eq!(
            decide_transition(state, &expected, &answer, 99, true),
            Transition::Reject(Rejection::Cancelled),
            "a question nobody is waiting on is not a question to argue about"
        );
    }
}

#[test]
fn a_removed_server_is_refused_before_its_own_name_is_compared() {
    let expected = expected_binding();
    let answer = matching_answer();

    assert_eq!(
        decide_transition(RequestState::Pending, &expected, &answer, 99, false),
        Transition::Reject(Rejection::RemovedServer)
    );
}

#[test]
fn every_generation_is_checked_separately() {
    let expected = expected_binding();
    type BreakGeneration = fn(&mut AnswerBinding<'static>);
    let cases: [(BreakGeneration, Rejection); 5] = [
        (|answer| answer.connection_generation += 1, Rejection::WrongConnection),
        (|answer| answer.client_generation += 1, Rejection::WrongClientGeneration),
        (
            |answer| answer.catalog_generation += 1,
            Rejection::WrongCatalogGeneration,
        ),
        (
            |answer| answer.request_generation += 1,
            Rejection::WrongRequestGeneration,
        ),
        (|answer| answer.user_identity = None, Rejection::WrongUser),
    ];

    for (break_it, expected_rejection) in cases {
        let mut answer = matching_answer();
        break_it(&mut answer);
        assert_eq!(
            decide_transition(RequestState::Pending, &expected, &answer, 99, true),
            Transition::Reject(expected_rejection)
        );
    }
}

#[test]
fn an_acp_scope_matches_only_its_own_session_and_tool_call() {
    let session = Scope::AcpSession {
        session_id: "r-session",
        tool_call_id: Some("q-call"),
    };

    assert_eq!(session, session);
    assert_ne!(
        session,
        Scope::AcpSession {
            session_id: "r-session",
            tool_call_id: None,
        }
    );
    assert_ne!(
        session,
        Scope::AcpSession {
            session_id: "s-session",
            tool_call_id: Some("q-call"),
        }
    );
    assert_ne!(session, Scope::AcpRequest(AcpRequestId::String("r-session")));
    assert_ne!(
        Scope::AcpRequest(AcpRequestId::Integer(7)),
        Scope::AcpRequest(AcpRequestId::String("7")),
        "a numeric id and its spelling are different ids"
    );
}

#[test]
fn only_the_three_known_actions_are_read_as_actions() {
    assert_eq!(parse_action(&Value::from("accept")), Action::Accept);
    assert_eq!(parse_action(&Value::from("decline")), Action::Decline);
    assert_eq!(parse_action(&Value::from("cancel")), Action::Cancel);
    assert_eq!(parse_action(&Value::from("Accept")), Action::Unknown);
    assert_eq!(parse_action(&Value::from(1)), Action::Unknown);
    assert_eq!(parse_action(&Value::Null), Action::Unknown);
    assert_eq!(parse_action(&serde_json::json!({})), Action::Unknown);
}

#[test]
fn limits_default_to_the_contract_bounds() {
    let limits = Limits::default();

    assert_eq!(limits.max_request_bytes, 128 * 1024);
    assert_eq!(limits.max_message_bytes, 8 * 1024);
    assert_eq!(limits.max_fields, 64);
    assert_eq!(limits.max_pattern_steps, 100_000);
    assert_eq!(limits.max_number_exponent_abs, 1_000_000);
    assert_eq!(limits.max_number_expanded_digits, 8192);
}

fn parsed(json: &str) -> Value {
    serde_json::from_str(json).expect("valid JSON")
}

#[test]
fn acp_and_modern_mcp_capability_fallbacks_stay_distinct() {
    let form = Capabilities { form: true, url: false };
    let both = Capabilities { form: true, url: true };
    let none = Capabilities::default();
    let cases = [
        ("{}", none, none),
        (r#"{"elicitation":null}"#, none, none),
        (r#"{"elicitation":{}}"#, none, form),
        (r#"{"elicitation":{"form":null,"url":null}}"#, none, none),
        (r#"{"elicitation":{"form":{},"url":{}}}"#, both, both),
    ];
    for (json, acp, mcp) in cases {
        let value = parsed(json);
        assert_eq!(parse_acp_capabilities(&value), acp, "{json}");
        assert_eq!(parse_modern_mcp_capabilities(&value), mcp, "{json}");
    }
}

#[test]
fn host_classification_warns_for_punycode_and_non_ascii_without_io() {
    assert_eq!(classify_host("example.test"), HostClassification::Ordinary);
    assert_eq!(classify_host("XN--e1awd7f.test"), HostClassification::Punycode);
    assert_eq!(classify_host("login.xn--pple-43d.test"), HostClassification::Punycode);
    assert_eq!(classify_host("exämple.test"), HostClassification::NonAscii);
}

#[test]
fn an_empty_host_is_ordinary() {
    assert_eq!(classify_host(""), HostClassification::Ordinary);
}

#[test]
fn only_the_superseded_mcp_revisions_are_legacy() {
    assert!(Wire::LegacyMcp202506.is_legacy());
    assert!(Wire::LegacyMcp202511.is_legacy());
    assert!(!Wire::ModernMcp.is_legacy());
    assert!(!Wire::Acp.is_legacy());
}

#[test]
fn an_unknown_mode_is_supported_by_nobody() {
    let everything = Capabilities { form: true, url: true };
    assert!(everything.supports(Mode::Form));
    assert!(everything.supports(Mode::Url));
    assert!(!everything.supports(Mode::Unknown));
    assert!(everything.any());
}

#[test]
fn intersecting_capabilities_keeps_only_what_both_sides_have() {
    let form_only = Capabilities { form: true, url: false };
    let url_only = Capabilities { form: false, url: true };
    assert_eq!(form_only.intersect(url_only), Capabilities::default());
    assert!(!form_only.intersect(url_only).any());
    assert_eq!(form_only.intersect(form_only), form_only);
}
