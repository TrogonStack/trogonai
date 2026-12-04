use super::*;

fn parsed(json: &str) -> Value {
    serde_json::from_str(json).expect("the test frame is valid JSON")
}

#[test]
fn a_frame_with_a_method_and_an_id_is_a_request_never_a_response() {
    let frame = parsed(r#"{"jsonrpc":"2.0","id":3,"method":"ping","result":{}}"#);
    assert!(matches!(classify(&frame), Ok(Message::Request { method: "ping", .. })));
}

#[test]
fn a_frame_with_a_method_and_no_id_is_a_notification_with_its_params() {
    let frame = parsed(r#"{"jsonrpc":"2.0","method":"note","params":{"a":1}}"#);
    let Ok(Message::Notification { method, params }) = classify(&frame) else {
        panic!("a notification");
    };
    assert_eq!(method, "note");
    assert_eq!(params, Some(&parsed(r#"{"a":1}"#)));
}

#[test]
fn a_response_is_matched_by_an_integer_or_a_text_id() {
    assert_eq!(
        classify(&parsed(r#"{"jsonrpc":"2.0","id":7,"result":null}"#)),
        Ok(Message::Response(ResponseId::Integer(7)))
    );
    assert_eq!(
        classify(&parsed(r#"{"jsonrpc":"2.0","id":"x","error":{}}"#)),
        Ok(Message::Response(ResponseId::Text("x")))
    );
    assert_eq!(
        classify(&parsed(r#"{"jsonrpc":"2.0","id":-1,"result":1}"#)),
        Err(ClassifyError::UnsupportedResponseId)
    );
}

#[test]
fn a_frame_that_is_not_a_response_envelope_is_not_taken_for_one() {
    for frame in [
        r#"[]"#,
        r#"{"jsonrpc":"2.0","method":7}"#,
        r#"{"jsonrpc":"1.0","id":1,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":{},"error":{}}"#,
        r#"{"jsonrpc":"2.0","result":{}}"#,
    ] {
        assert_eq!(classify(&parsed(frame)), Err(ClassifyError::NotAMessage), "{frame}");
    }
}

#[test]
fn replies_are_addressed_to_the_id_the_request_carried_or_to_null() {
    let id = request_id_of(r#"{"jsonrpc":"2.0","id":"abc","method":"m"}"#);
    assert_eq!(
        result_response(&id, &Value::Null),
        r#"{"jsonrpc":"2.0","id":"abc","result":null}"#
    );
    assert_eq!(
        error_response(&request_id_of("not json"), METHOD_NOT_FOUND, "say \"no\""),
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32601,"message":"say \"no\""}}"#
    );
}
