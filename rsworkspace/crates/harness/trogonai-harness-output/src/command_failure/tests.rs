use super::*;

#[test]
fn a_failure_is_still_the_document_the_caller_was_promised() {
    assert_eq!(
        CommandFailureSnapshot::new("models", "could not list \"models\"", "ConnectionRefused").render_json(),
        r#"{"kind":"models","error":"could not list \"models\"","code":"ConnectionRefused"}"#
    );
}

#[test]
fn a_message_quoting_what_was_typed_cannot_end_the_document_early() {
    let rendered = CommandFailureSnapshot::new("run", "no such file: a\"}\n\u{1b}[31m", "NotFound").render_json();
    let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("an escaped message is still one document");
    assert_eq!(parsed["error"], "no such file: a\"}\n\u{1b}[31m");
    assert_eq!(parsed["code"], "NotFound");
}
