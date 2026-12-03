use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_types::{ToolCallId, ToolLinkedResource, ToolOutputFragment};

use super::*;

fn call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a call id"),
        ToolName::new(name).expect("a tool name"),
        arguments_json.to_owned(),
    )
}

fn traced(call: &ToolCall) -> String {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
    trace_denied_web_search(&tracer, TraceContext::new(), call, DenialReason::UserDenied);
    sink.written()
}

#[test]
fn linked_resource_fields_cannot_bypass_the_result_budget() {
    let resource = ToolLinkedResource::new("file:///report", Some("text/plain".to_owned()), Some("x".repeat(128)))
        .expect("a resource");
    let (content, fragments) = retain_output_fragments(
        "file:///report".to_owned(),
        vec![ToolOutputFragment::LinkedResource(resource)],
        OutputLimit { max_bytes: 64 },
    );

    assert!(fragments.is_empty());
    assert!(content.contains("structured content omitted"));
    assert!(content.len() <= 64);
}

#[test]
fn only_a_result_the_transcript_cuts_carries_its_complete_text() {
    let limit = OutputLimit { max_bytes: 64 };

    assert!(truncated_text(&"x".repeat(64), limit).is_none());
    let cut = "x".repeat(65);
    assert_eq!(truncated_text(&cut, limit).expect("kept").as_str(), cut);
}

mod admitted_call_tests;

#[test]
fn only_a_refused_search_is_traced_this_way() {
    assert_eq!(traced(&call("read_file", r#"{"query":"anything"}"#)), "");
}

#[test]
fn a_query_that_cannot_be_parsed_is_still_worth_a_line() {
    let written = traced(&call("web_search", "{not json"));
    assert!(written.contains("event=web_search_denied"), "{written}");
    assert!(
        written.contains("call_id=q-call tool_name=web_search query=<invalid-json> reason=user_denied"),
        "{written}"
    );
}

#[test]
fn arguments_with_nothing_to_show_are_not_a_line() {
    assert_eq!(traced(&call("web_search", r#"{"limit":3}"#)), "");
    assert_eq!(traced(&call("web_search", r#"{"query":7}"#)), "");
    assert_eq!(traced(&call("web_search", r#"["query"]"#)), "");
}

#[test]
fn a_secret_somebody_searched_for_does_not_reach_the_line() {
    let written = traced(&call(
        "web_search",
        "{\"query\":\"why does gh\x70_0123456789abcdefghijklmnopqrstuvwxyzAB fail\"}",
    ));
    assert!(
        !written.contains("gh\x70_0123456789abcdefghijklmnopqrstuvwxyzAB"),
        "{written}"
    );
    assert!(written.contains("[redacted]"), "{written}");
}

#[test]
fn the_recorded_size_is_the_query_as_sent() {
    let query = "q".repeat(MAX_DENIED_QUERY_PREVIEW_BYTES + 40);
    let written = traced(&call("web_search", &serde_json::json!({ "query": query }).to_string()));
    assert!(
        written.contains(&format!("query_bytes={}", MAX_DENIED_QUERY_PREVIEW_BYTES + 40)),
        "the count is of what was sent, not of what is shown: {written}"
    );
    let shown = written
        .split("query=")
        .nth(1)
        .and_then(|tail| tail.split(" query_bytes=").next())
        .expect("a preview");
    assert_eq!(shown.len(), MAX_DENIED_QUERY_PREVIEW_BYTES);
}

#[test]
fn a_query_cannot_move_the_cursor_of_whatever_shows_the_line() {
    let written = traced(&call(
        "web_search",
        &serde_json::json!({ "query": "red \u{1b}[31mand\u{1b}[0m\nnewline" }).to_string(),
    ));
    assert!(!written.contains('\u{1b}'), "{written}");
    assert_eq!(
        written.lines().count(),
        1,
        "a second line would read as a second event: {written}"
    );
    assert!(written.contains("query=red and"), "{written}");
}

#[test]
fn a_trace_with_nowhere_to_go_formats_nothing() {
    let tracer = Tracer::disabled();
    trace_denied_web_search(
        &tracer,
        TraceContext::new(),
        &call("web_search", r#"{"query":"anything"}"#),
        DenialReason::PolicyDenied,
    );
}

#[test]
fn each_reason_is_named_the_way_the_contract_spells_it() {
    for (reason, tag) in [
        (DenialReason::UserDenied, "user_denied"),
        (DenialReason::AutoDenied, "auto_denied"),
        (DenialReason::PolicyDenied, "policy_denied"),
        (DenialReason::PermissionRequired, "permission_required"),
    ] {
        let sink = Arc::new(CapturingTraceSink::new());
        let tracer = Tracer::disabled().with_sink(sink.clone());
        trace_denied_web_search(
            &tracer,
            TraceContext::new(),
            &call("web_search", r#"{"query":"anything"}"#),
            reason,
        );
        assert!(sink.written().contains(&format!("reason={tag}")));
    }
}
