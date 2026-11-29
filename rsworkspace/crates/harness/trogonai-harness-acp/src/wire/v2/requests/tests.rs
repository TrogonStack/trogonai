#[test]
fn a_version_two_resume_replays_only_when_asked_to_from_the_start() {
    assert_eq!(replays_from_start(Some(&json!({"sessionId": "s1"}))), Ok(false));
    assert_eq!(
        replays_from_start(Some(&json!({"sessionId": "s1", "replayFrom": null}))),
        Ok(false)
    );
    assert_eq!(
        replays_from_start(Some(&json!({"replayFrom": {"type": "start"}}))),
        Ok(true)
    );
    for cursor in [
        json!({"type": "message", "messageId": "m1"}),
        json!({"type": "_custom"}),
        json!({}),
        json!("start"),
    ] {
        assert_eq!(
            replays_from_start(Some(&json!({"replayFrom": cursor}))),
            Err(InvalidParamsError::UnsupportedReplayCursor),
            "{cursor}"
        );
    }
}

use serde_json::json;

use super::*;

#[test]
fn a_version_two_config_change_names_its_value_type() {
    assert_eq!(
        parse_set_config_option(Some(&json!({"configId": "mode", "value": "review"}))),
        Err(InvalidParamsError::MissingMember("type"))
    );

    let params = json!({"sessionId": "s1", "configId": "mode", "type": "id", "value": "review"});
    let request = parse_set_config_option(Some(&params)).expect("valid params");
    assert_eq!((request.config_id, request.value), ("mode", "review"));
    assert_eq!(request.params, &params);
}

#[test]
fn a_value_that_is_not_an_id_is_refused_rather_than_read_as_a_choice() {
    for params in [
        json!({"configId": "fast", "type": "boolean", "value": true}),
        json!({"configId": "fast", "type": "boolean", "value": "true"}),
        json!({"configId": "fast", "type": "_custom", "value": "x"}),
    ] {
        assert_eq!(
            parse_set_config_option(Some(&params)),
            Err(InvalidParamsError::NotAnIdValue),
            "{params}"
        );
    }
}

#[test]
fn an_id_value_must_still_be_text() {
    assert_eq!(
        parse_set_config_option(Some(&json!({"configId": "mode", "type": "id", "value": 3}))),
        Err(InvalidParamsError::MissingMember("value"))
    );
    assert_eq!(
        parse_set_config_option(Some(&json!({"configId": "mode", "type": "id"}))),
        Err(InvalidParamsError::MissingMember("value"))
    );
}
