use serde_json::json;

use super::*;

#[test]
fn invalid_params_read_as_the_words_the_client_is_told() {
    assert_eq!(InvalidParamsError::Missing.to_string(), "Missing params");
    assert_eq!(InvalidParamsError::NotAnObject.to_string(), "Params must be object");
    for (member, told) in [
        ("modeId", "Missing modeId"),
        ("configId", "Missing configId"),
        ("value", "Missing value"),
        ("sessionId", "Missing sessionId"),
    ] {
        assert_eq!(InvalidParamsError::MissingMember(member).to_string(), told);
    }
}

#[test]
fn set_mode_params_must_be_an_object_naming_a_mode() {
    assert_eq!(parse_set_mode(None), Err(InvalidParamsError::Missing));
    assert_eq!(parse_set_mode(Some(&json!([]))), Err(InvalidParamsError::NotAnObject));
    assert_eq!(
        parse_set_mode(Some(&json!({"modeId": 7}))),
        Err(InvalidParamsError::MissingMember("modeId"))
    );

    let params = json!({"sessionId": "s1", "modeId": "review"});
    let request = parse_set_mode(Some(&params)).expect("valid params");
    assert_eq!(request.mode_id, "review");
    assert_eq!(request.params, &params);
}

#[test]
fn set_config_option_params_require_the_option_before_its_value() {
    assert_eq!(
        parse_set_config_option(Some(&json!({"value": "x"}))),
        Err(InvalidParamsError::MissingMember("configId"))
    );
    assert_eq!(
        parse_set_config_option(Some(&json!({"configId": "mode"}))),
        Err(InvalidParamsError::MissingMember("value"))
    );

    let params = json!({"configId": "mode", "value": "review"});
    let request = parse_set_config_option(Some(&params)).expect("valid params");
    assert_eq!((request.config_id, request.value), ("mode", "review"));
}

#[test]
fn a_config_option_id_is_read_without_requiring_the_rest_of_the_request() {
    assert_eq!(config_option_id(Some(&json!({"configId": "mode"}))), Some("mode"));
    assert_eq!(config_option_id(Some(&json!({"configId": 1}))), None);
    assert_eq!(config_option_id(None), None);
}

#[test]
fn a_session_id_is_read_only_when_it_is_a_string_member_of_an_object() {
    assert_eq!(session_id(&json!({"sessionId": "s1"})), Some("s1"));
    assert_eq!(session_id(&json!({"sessionId": 1})), None);
    assert_eq!(session_id(&json!({})), None);
    assert_eq!(session_id(&json!(["sessionId"])), None);
}

#[test]
fn a_required_session_id_tells_no_params_from_no_session_named() {
    assert_eq!(required_session_id(None), Err(InvalidParamsError::Missing));
    // Not an object is still "names no session", never "must be object".
    for unnamed in [json!({}), json!([]), json!({"sessionId": 1})] {
        assert_eq!(
            required_session_id(Some(&unnamed)),
            Err(InvalidParamsError::MissingMember("sessionId"))
        );
    }
    assert_eq!(required_session_id(Some(&json!({"sessionId": "s1"}))), Ok("s1"));
}

#[test]
fn a_cancellation_names_the_request_it_cancels() {
    assert_eq!(cancelled_request_id(Some(&json!({"requestId": 42}))), Some(&json!(42)));
    assert_eq!(cancelled_request_id(Some(&json!([42]))), None);
    assert_eq!(cancelled_request_id(None), None);
}

#[test]
fn permission_responses_map_canonical_option_ids() {
    let cases = [
        (
            "{\"outcome\":{\"outcome\":\"selected\",\"optionId\":\"allow_once\"}}",
            PromptAnswer::Once,
        ),
        (
            "{\"outcome\":{\"outcome\":\"selected\",\"optionId\":\"allow_always\"}}",
            PromptAnswer::Always,
        ),
        (
            "{\"outcome\":{\"outcome\":\"selected\",\"optionId\":\"reject_once\"}}",
            PromptAnswer::Deny,
        ),
        ("{\"outcome\":{\"outcome\":\"cancelled\"}}", PromptAnswer::Deny),
    ];
    for (json, expected) in cases {
        let parsed: serde_json::Value = serde_json::from_str(json).expect("valid json fixture");
        assert_eq!(parse_permission_decision(&parsed), Some(expected));
    }

    let malformed_cases = [
        "{\"outcome\":{\"outcome\":\"selected\"}}",
        "{\"outcome\":{\"outcome\":\"selected\",\"optionId\":\"allow_forever\"}}",
        "{\"outcome\":{\"outcome\":\"granted\"}}",
        "{\"outcome\":\"selected\"}",
        "{}",
        "[]",
    ];
    for json in malformed_cases {
        let parsed: serde_json::Value = serde_json::from_str(json).expect("valid json fixture");
        assert_eq!(parse_permission_decision(&parsed), None);
    }
}
