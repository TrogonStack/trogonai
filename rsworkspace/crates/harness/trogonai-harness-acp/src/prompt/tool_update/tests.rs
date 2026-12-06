use std::sync::Arc;

use trogonai_harness_contracts::{DenialReason, PermissionDenied};
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_types::ToolName;

use super::*;

fn acp_tracer() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some(ACP_TRACE_SCOPE)))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn produced(output: &str, status: ToolExecutionStatus) -> ToolExecutionResult {
    match status {
        ToolExecutionStatus::Success => ToolExecutionResult::success(output),
        ToolExecutionStatus::Failure => ToolExecutionResult::failure(output),
    }
}

#[test]
fn short_output_is_shown_whole() {
    let (tracer, sink) = acp_tracer();
    let result = produced("wrote 3 lines", ToolExecutionStatus::Success);

    assert_eq!(tool_update_content_text(&result, &tracer), "wrote 3 lines");
    assert!(sink.written().is_empty());
}

#[test]
fn long_output_is_clipped_to_the_budget() {
    let (tracer, _sink) = acp_tracer();
    let result = produced(&"a".repeat(500), ToolExecutionStatus::Success);

    assert_eq!(
        tool_update_content_text(&result, &tracer).len(),
        MAX_UPDATE_CONTENT_BYTES
    );
}

#[test]
fn clipping_never_cuts_a_character_in_half() {
    let (tracer, _sink) = acp_tracer();
    let result = produced(&"\u{e9}".repeat(500), ToolExecutionStatus::Success);

    let shown = tool_update_content_text(&result, &tracer);

    assert_eq!(shown.len(), MAX_UPDATE_CONTENT_BYTES);
    assert!(shown.chars().all(|character| character == '\u{e9}'));
}

#[test]
fn output_that_is_not_text_is_replaced_and_the_replacement_is_traced() {
    let (tracer, sink) = acp_tracer();
    let result = produced("before\u{0}after", ToolExecutionStatus::Success);

    assert_eq!(
        tool_update_content_text(&result, &tracer),
        "binary or non-utf8 tool output omitted"
    );
    assert!(sink.written().contains("bytes=12"), "{}", sink.written());
}

#[test]
fn a_refusal_is_shown_whole_however_long_it_is() {
    let (tracer, _sink) = acp_tracer();
    let denied = PermissionDenied::new(
        ToolName::new("run_command").expect("a tool name"),
        DenialReason::AutoDenied,
    )
    .to_json();
    assert!(denied.len() > MAX_UPDATE_CONTENT_BYTES);
    let result = produced(&denied, ToolExecutionStatus::Failure);

    assert_eq!(tool_update_content_text(&result, &tracer), denied);
}

#[test]
fn a_refusal_body_that_came_back_as_a_success_is_clipped_like_anything_else() {
    let (tracer, _sink) = acp_tracer();
    let denied = PermissionDenied::new(
        ToolName::new("run_command").expect("a tool name"),
        DenialReason::AutoDenied,
    )
    .to_json();
    let result = produced(&denied, ToolExecutionStatus::Success);

    assert_eq!(
        tool_update_content_text(&result, &tracer).len(),
        MAX_UPDATE_CONTENT_BYTES
    );
}

#[test]
fn a_failure_that_is_not_a_refusal_is_clipped_like_anything_else() {
    let (tracer, _sink) = acp_tracer();
    let result = produced(&"e".repeat(500), ToolExecutionStatus::Failure);

    assert_eq!(
        tool_update_content_text(&result, &tracer).len(),
        MAX_UPDATE_CONTENT_BYTES
    );
}
