use serde_json::json;

use super::*;

const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

#[test]
fn a_prompt_carrying_traceparent_continues_the_clients_trace() {
    let params = json!({
        "sessionId": "s1",
        "_meta": { "traceparent": PARENT, "tracestate": "vendor=opaque" }
    });

    let parent = remote_parent(Some(&params)).expect("a parent to continue");

    assert_eq!(parent.context.traceparent(), PARENT);
    assert_eq!(
        parent.trace_state.as_ref().map(TraceState::as_str),
        Some("vendor=opaque")
    );
}

#[test]
fn a_prompt_without_meta_or_with_an_invalid_traceparent_starts_its_own_trace() {
    assert_eq!(remote_parent(None), None);
    assert_eq!(remote_parent(Some(&json!({ "sessionId": "s1" }))), None);
    let forbidden = json!({ "_meta": { "traceparent": PARENT.replacen("00", "ff", 1) } });
    assert_eq!(remote_parent(Some(&forbidden)), None);
    let not_text = json!({ "_meta": { "traceparent": 7 } });
    assert_eq!(remote_parent(Some(&not_text)), None);
}

#[test]
fn a_nested_vendor_traceparent_is_not_read() {
    // Only the root keys are reserved; a vendor namespace is someone
    // else's format.
    let nested = json!({ "_meta": { "otel": { "traceparent": PARENT } } });

    assert_eq!(remote_parent(Some(&nested)), None);
}
