use super::*;

#[test]
fn a_whole_number_is_an_id_trogonai_can_answer() {
    assert!(valid_legacy_server_request_id(&serde_json::json!(7)));
    assert!(valid_legacy_server_request_id(&serde_json::json!(-7)));
}

#[test]
fn a_number_trogonai_could_not_give_back_unchanged_is_refused() {
    assert!(!valid_legacy_server_request_id(&serde_json::json!(1.5)));
    let too_large: Value = serde_json::from_str("99999999999999999999999").expect("valid JSON number");
    assert!(!valid_legacy_server_request_id(&too_large));
}

#[test]
fn a_short_string_is_an_id_trogonai_can_answer() {
    assert!(valid_legacy_server_request_id(&serde_json::json!("req-1")));
    assert!(valid_legacy_server_request_id(&Value::String(
        "x".repeat(MAX_STRING_ID_BYTES)
    )));
}

#[test]
fn an_id_long_enough_to_be_a_payload_is_refused() {
    assert!(!valid_legacy_server_request_id(&Value::String(
        "x".repeat(MAX_STRING_ID_BYTES + 1)
    )));
}

#[test]
fn nothing_that_is_not_a_number_or_a_string_is_an_id() {
    assert!(!valid_legacy_server_request_id(&Value::Null));
    assert!(!valid_legacy_server_request_id(&serde_json::json!(true)));
    assert!(!valid_legacy_server_request_id(&serde_json::json!([1])));
    assert!(!valid_legacy_server_request_id(&serde_json::json!({})));
}

#[test]
fn a_refusal_carries_the_id_it_is_answering() {
    assert_eq!(
        legacy_server_request_error(&serde_json::json!(7), -32601, "no such method"),
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32601,"message":"no such method"}}"#,
    );
}

#[test]
fn a_message_carrying_a_quote_arrives_as_the_message() {
    let rendered = legacy_server_request_error(&serde_json::json!("a"), -1, "she said \"no\"");
    let parsed: Value = serde_json::from_str(&rendered).expect("a well formed frame");
    assert_eq!(parsed["error"]["message"], "she said \"no\"");
    assert_eq!(parsed["id"], "a");
}
