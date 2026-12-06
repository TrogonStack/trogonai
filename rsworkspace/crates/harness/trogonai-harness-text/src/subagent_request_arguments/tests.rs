use super::*;
use trogonai_harness_types::{ToolCallId, ToolName};

#[test]
fn flat_run_arguments_gain_a_request_wrapper() {
    assert_eq!(
        normalize_subagent_request_arguments(r#"{"action":"run","task":"review"}"#),
        Some(r#"{"request":{"action":"run","task":"review"}}"#.to_owned())
    );
}

#[test]
fn canonical_nested_arguments_are_left_alone() {
    assert!(normalize_subagent_request_arguments(r#"{"request":{"action":"run","task":"canonical"}}"#).is_none());
}

#[test]
fn a_request_nested_inside_command_is_unwrapped() {
    // The shape qwen sent first in every children-fanout replay run.
    assert_eq!(
        normalize_subagent_request_arguments(
            r#"{"command":{"request":{"action":"run","task":"sum parts/east.txt","isolation":"shared"}}}"#
        ),
        Some(r#"{"request":{"action":"run","task":"sum parts/east.txt","isolation":"shared"}}"#.to_owned())
    );
}

#[test]
fn a_request_beside_a_command_branch_is_not_guessed_at() {
    for arguments in [
        r#"{"command":{"request":{"action":"run","task":"x"},"create":{"name":"a"}}}"#,
        r#"{"command":{"request":{"action":"run","task":"x"}},"isolation":"shared"}"#,
    ] {
        assert!(normalize_subagent_request_arguments(arguments).is_none(), "{arguments}");
    }
}

#[test]
fn legacy_command_shapes_are_not_normalized() {
    assert!(
        normalize_subagent_request_arguments(r#"{"command":{"lifecycle":{"id":"child-4","action":"cancel"}}}"#)
            .is_none()
    );
}

#[test]
fn legacy_subagent_command_branches_are_named() {
    assert_eq!(
        legacy_subagent_action(r#"{"command":{"lifecycle":{"id":"child-4"}}}"#),
        Some("lifecycle")
    );
    assert_eq!(
        legacy_subagent_action(r#"{"command":{"run":{},"extra":{}}}"#),
        Some("unknown")
    );
    assert!(legacy_subagent_action(r#"{"action":"run"}"#).is_none());
    assert!(
        legacy_subagent_action(r#"{"command":{"request":{"action":"run","task":"x"}}}"#).is_none(),
        "a request inside command is kept for the normalizer to unwrap, not dropped as a removed command"
    );
}

#[test]
fn subagent_result_content_compacts_extra_fields() {
    assert_eq!(
        project_subagent_result_content(r#"{"ok":true,"result":"done","error_code":null,"trace_id":"x"}"#),
        Some(r#"{"ok":true,"result":"done","error_code":null}"#.to_owned())
    );
    assert!(project_subagent_result_content(r#"{"ok":true,"result":"done","error_code":null}"#).is_none());
}

fn subagent_call(id: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("id"),
        ToolName::new("subagent").expect("name"),
        arguments_json.to_owned(),
    )
}

fn is_subagent(name: &str) -> bool {
    name == "subagent"
}

#[test]
fn subagent_request_normalization_follows_effective_attempt_advertisement() {
    let calls = [
        subagent_call("flat", r#"{"action":"run","task":"review"}"#),
        subagent_call(
            "message",
            r#"{"request":{"action":"message","agent":"reviewer","message":"review"}}"#,
        ),
        subagent_call("canonical", r#"{"request":{"action":"run","task":"canonical"}}"#),
        subagent_call(
            "legacy",
            r#"{"command":{"lifecycle":{"id":"child-4","action":"cancel"}}}"#,
        ),
    ];
    let normalized = normalize_subagent_request_tool_calls(true, &calls, is_subagent).expect("changed");
    assert_eq!(
        normalized[0].arguments_json,
        r#"{"request":{"action":"run","task":"review"}}"#
    );
    assert_eq!(normalized[1].arguments_json, calls[1].arguments_json);
    assert_eq!(normalized[2].arguments_json, calls[2].arguments_json);
    assert_eq!(normalized[3].arguments_json, calls[3].arguments_json);
    assert!(normalize_subagent_request_tool_calls(false, &calls, is_subagent).is_none());
}
