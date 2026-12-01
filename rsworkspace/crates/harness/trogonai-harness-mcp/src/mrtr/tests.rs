use super::*;

const REQUEST_SET: &str = r#"{"sample":{"method":"sampling/createMessage","params":{"messages":[],"maxTokens":8}},"roots":{"method":"roots/list"},"form":{"method":"elicitation/create","params":{"message":"Continue?","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}},"required":["confirmed"]}}},"url":{"method":"elicitation/create","params":{"mode":"url","message":"Authenticate","url":"https://example.test/auth"}}}"#;

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("the fixture is valid JSON")
}

#[test]
fn the_request_union_is_closed_and_an_unknown_method_is_refused() {
    let result = parse(
        r#"{"inputRequests":{"sample":{"method":"sampling/createMessage","params":{"messages":[],"maxTokens":8}},"roots":{"method":"roots/list"},"form":{"method":"elicitation/create","params":{"message":"Continue?","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}},"required":["confirmed"]}}}},"requestState":"opaque"}"#,
    );
    let required =
        parse_input_required(&result, &Limits::default()).expect("every method in the fixture is one of the three");
    assert_eq!(required.requests.len(), 3);
    assert_eq!(required.request_state_json.as_deref(), Some("\"opaque\""));

    let invalid = parse(r#"{"inputRequests":{"bad":{"method":"custom/request","params":{}}}}"#);
    assert_eq!(
        parse_input_required(&invalid, &Limits::default()),
        Err(Error::InvalidInputRequired)
    );
}

#[test]
fn a_result_that_asks_for_nothing_at_all_is_not_an_input_request() {
    assert_eq!(
        parse_input_required(&parse(r#"{"content":[]}"#), &Limits::default()),
        Err(Error::InvalidInputRequired)
    );
    assert_eq!(
        parse_input_required(&parse("[]"), &Limits::default()),
        Err(Error::InvalidInputRequired)
    );
}

#[test]
fn responses_require_exact_keys_and_method_specific_results() {
    let requests =
        parse_request_json(REQUEST_SET, &Limits::default()).expect("the fixture asks four answerable questions");
    validate_responses(
            &requests,
            r#"{"sample":{"role":"assistant","content":{"type":"text","text":"done"},"model":"fixture"},"roots":{"roots":[{"uri":"file:///tmp"}]},"form":{"action":"accept","content":{"confirmed":true}},"url":{"action":"accept"}}"#,
            &Limits::default(),
        )
        .expect("every answer matches the question it answers");

    for answers in [
        r#"{"sample":{"role":"assistant","content":{"type":"text","text":"done"},"model":"fixture"},"roots":{"roots":[]}}"#,
        r#"{"sample":{"role":"assistant","content":{"type":"text","text":"done"},"model":"fixture"},"roots":{"roots":[]},"form":{"action":"accept","content":{"confirmed":"yes"}},"url":{"action":"accept"}}"#,
        r#"{"sample":{"roots":[]},"roots":{"roots":[]},"form":{"action":"decline"},"url":{"action":"accept"}}"#,
    ] {
        assert_eq!(
            validate_responses(&requests, answers, &Limits::default()),
            Err(Error::InvalidInputResponses)
        );
    }
}

#[test]
fn opaque_request_state_is_bounded_before_it_is_retained() {
    let result = parse(r#"{"inputRequests":{},"requestState":[[[[true]]]]}"#);
    assert_eq!(
        parse_input_required(
            &result,
            &Limits {
                max_depth: 3,
                ..Limits::default()
            }
        ),
        Err(Error::MetadataLimitExceeded)
    );
}

#[test]
fn a_rendered_request_set_parses_back_into_the_same_requests() {
    let limits = Limits::default();
    let requests = parse_request_json(REQUEST_SET, &limits).expect("the fixture parses on the modern wire");
    let rendered = render_requests(&requests);
    assert_eq!(
        parse_request_json(&rendered, &limits).expect("what we render, we read"),
        requests
    );
    assert!(rendered.contains(r#""roots":{"method":"roots/list"}"#));
    assert_eq!(render_requests(&[]), "{}");
}

#[test]
fn sampling_asks_are_refused_without_a_positive_token_budget() {
    let limits = Limits::default();
    for params in [
        r#"{"messages":[]}"#,
        r#"{"messages":[],"maxTokens":0}"#,
        r#"{"messages":[],"maxTokens":-4}"#,
        r#"{"messages":[],"maxTokens":"8"}"#,
        r#"{"messages":{},"maxTokens":8}"#,
        r#"{"messages":[],"maxTokens":8,"includeContext":"everything"}"#,
        r#"{"messages":[],"maxTokens":8,"temperature":"warm"}"#,
        r#"{"messages":[],"maxTokens":8,"toolChoice":{"mode":"maybe"}}"#,
        r#"{"messages":[],"maxTokens":8,"tools":[{"name":"read"}]}"#,
        r#"{"messages":[{"role":"system","content":{"type":"text","text":"x"}}],"maxTokens":8}"#,
    ] {
        let text = format!(r#"{{"sample":{{"method":"sampling/createMessage","params":{params}}}}}"#);
        assert_eq!(
            parse_request_json(&text, &limits),
            Err(Error::InvalidInputRequired),
            "{params}"
        );
    }
    let accepted = format!(
        r#"{{"sample":{{"method":"sampling/createMessage","params":{}}}}}"#,
        r#"{"messages":[{"role":"user","content":[{"type":"tool_result","toolUseId":"a","content":[{"type":"text","text":"x"}]}]}],"maxTokens":8,"stopSequences":["stop"],"metadata":{},"modelPreferences":{},"toolChoice":{"mode":"auto"},"tools":[{"name":"read","inputSchema":{}}]}"#
    );
    assert!(parse_request_json(&accepted, &limits).is_ok());
}

#[test]
fn a_roots_ask_carries_its_params_only_when_the_server_sent_any() {
    let limits = Limits::default();
    let bare = parse_request_json(r#"{"roots":{"method":"roots/list"}}"#, &limits).expect("params are optional here");
    assert_eq!(
        bare[0].payload,
        RequestPayload::RootsList(RootsRequest { params_json: None })
    );
    let carried = parse_request_json(
        r#"{"roots":{"method":"roots/list","params":{"_meta":{"trace":"1"}}}}"#,
        &limits,
    )
    .expect("an object _meta is allowed");
    assert_eq!(
        carried[0].payload,
        RequestPayload::RootsList(RootsRequest {
            params_json: Some(r#"{"_meta":{"trace":"1"}}"#.to_owned()),
        })
    );
    assert_eq!(
        parse_request_json(
            r#"{"roots":{"method":"roots/list","params":{"_meta":"trace"}}}"#,
            &limits,
        ),
        Err(Error::InvalidInputRequired)
    );
}

#[test]
fn url_consent_reads_the_strongest_refusal_out_of_the_answers() {
    let limits = Limits::default();
    let requests = parse_request_json(
            r#"{"first":{"method":"elicitation/create","params":{"mode":"url","message":"One","url":"https://example.test/one"}},"second":{"method":"elicitation/create","params":{"mode":"url","message":"Two","url":"https://example.test/two"}}}"#,
            &limits,
        )
        .expect("both asks are url elicitations");

    for (answers, expected) in [
        (
            r#"{"first":{"action":"accept"},"second":{"action":"accept"}}"#,
            elicitation::LegacyUrlConsent::Accepted,
        ),
        (
            r#"{"first":{"action":"accept"},"second":{"action":"decline"}}"#,
            elicitation::LegacyUrlConsent::Declined,
        ),
        (
            r#"{"first":{"action":"decline"},"second":{"action":"cancel"}}"#,
            elicitation::LegacyUrlConsent::Cancelled,
        ),
    ] {
        assert_eq!(legacy_url_consent(&requests, answers, &limits), Ok(expected));
    }
}

#[test]
fn url_consent_refuses_anything_that_is_not_a_url_elicitation() {
    let limits = Limits::default();
    let requests = parse_request_json(
            r#"{"roots":{"method":"roots/list"},"form":{"method":"elicitation/create","params":{"message":"Continue?","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}}}}}}"#,
            &limits,
        )
        .expect("the fixture parses");
    assert_eq!(
        legacy_url_consent(
            &requests,
            r#"{"roots":{"roots":[]},"form":{"action":"accept","content":{"confirmed":true}}}"#,
            &limits,
        ),
        Err(Error::InvalidInputResponses)
    );
}

#[test]
fn a_request_set_is_bounded_before_any_of_it_is_read() {
    assert_eq!(
        parse_request_json(
            r#"{"a":{"method":"roots/list"},"b":{"method":"roots/list"}}"#,
            &Limits {
                max_requests: 1,
                ..Limits::default()
            },
        ),
        Err(Error::InvalidInputRequired)
    );
    assert_eq!(
        parse_request_json(
            r#"{"a":{"method":"roots/list"}}"#,
            &Limits {
                max_json_bytes: 4,
                ..Limits::default()
            },
        ),
        Err(Error::MetadataLimitExceeded)
    );
    assert_eq!(
        parse_request_json(r#"{"":{"method":"roots/list"}}"#, &Limits::default()),
        Err(Error::InvalidInputRequired)
    );
    assert_eq!(
        parse_request_json("not json", &Limits::default()),
        Err(Error::InvalidInputRequired)
    );
}
