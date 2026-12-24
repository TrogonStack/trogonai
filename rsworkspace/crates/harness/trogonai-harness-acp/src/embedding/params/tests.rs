use super::*;

#[test]
fn params_serialize_to_the_exact_bytes_the_json_macro_produced() {
    let blocks = vec![serde_json::from_str::<Value>(r#"{"type":"text","text":"hi"}"#).unwrap()];
    let cases = [
        (initialize(), r#"{"protocolVersion":1}"#),
        (load("s1"), r#"{"sessionId":"s1"}"#),
        (open(), "{}"),
        (
            prompt("s1", blocks.clone()),
            r#"{"sessionId":"s1","prompt":[{"type":"text","text":"hi"}]}"#,
        ),
        (
            resume("s1"),
            r#"{"sessionId":"s1","prompt":[],"_meta":{"trogonai":{"journalResume":true,"continueRecovery":true}}}"#,
        ),
        (
            resume_fresh("s1"),
            r#"{"sessionId":"s1","prompt":[],"_meta":{"trogonai":{"journalResume":true,"continueRecovery":true,"freshOutput":true}}}"#,
        ),
        (
            run_pending("s1", &Value::Array(blocks), "in-1"),
            r#"{"sessionId":"s1","prompt":[{"type":"text","text":"hi"}],"_meta":{"trogonai":{"journalInputId":"in-1"}}}"#,
        ),
        (
            rerun_tool("s1", "call-1"),
            r#"{"sessionId":"s1","prompt":[],"_meta":{"trogonai":{"journalResume":true,"continueRecovery":true,"journalRerun":"call-1"}}}"#,
        ),
        (
            selected("allow_once"),
            r#"{"outcome":{"outcome":"selected","optionId":"allow_once"}}"#,
        ),
    ];
    for (value, expected) in cases {
        assert_eq!(value.to_string(), expected);
    }
}
