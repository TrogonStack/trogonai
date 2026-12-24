use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn subagent_call(arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("subagent").expect("name"),
        arguments_json.to_owned(),
    )
}

#[test]
fn a_message_action_names_the_agent_and_its_preview() {
    let call = subagent_call(r#"{"action":"message","agent":"Reviewer","message":"Check the diff"}"#);
    let action = subagent_action(&call, SubagentActionState::Active).expect("action");
    assert_eq!(action.label, "Reviewer working");
    assert_eq!(action.detail, "· Check the diff");
}

#[test]
fn a_pending_result_does_not_claim_completion() {
    let call = subagent_call(r#"{"action":"run","task":"long task"}"#);
    let line = subagent_status_line(&call, r#"{"pending":true,"ok":true}"#).expect("line");
    assert_eq!(line, "Subagent still running · long task");
    assert!(subagent_status_line(&call, r#"{"ok":true,"result":"done"}"#).is_none());
}

#[test]
fn only_structured_child_failures_change_the_failure_label() {
    let call = subagent_call("{}");
    assert_eq!(
        subagent_failure_label(&call, r#"{"ok":false,"error_code":"child_interrupted"}"#),
        "Interrupted"
    );
    assert_eq!(
        subagent_failure_label(&call, r#"{"ok":false,"error_code":"child_cancelled"}"#),
        "Interrupted"
    );
    assert_eq!(subagent_failure_label(&call, "child_interrupted"), "Failed");
    assert_eq!(
        subagent_failure_label(&call, r#"{"ok":false,"error_code":"child_failed"}"#),
        "Failed"
    );
    assert_eq!(
        subagent_failure_label(&call, r#"{"ok":false,"error_code":"child_busy"}"#),
        "Busy"
    );
}

#[test]
fn receipts_describe_message_delivery_rather_than_child_completion() {
    let call = subagent_call(r#"{"request":{"action":"message","agent":"reviewer","message":"check this"}}"#);
    for (output, label) in [
        (
            r#"{"ok":true,"delivery":"queued"}"#,
            "reviewer feedback queued · check this",
        ),
        (
            r#"{"ok":true,"delivery":"applied"}"#,
            "reviewer feedback applied · check this",
        ),
        (
            r#"{"ok":false,"delivery":"not_applied"}"#,
            "reviewer feedback not applied · check this",
        ),
    ] {
        let line = subagent_status_line(&call, output).expect("line");
        assert_eq!(line, label);
    }
    assert!(subagent_status_line(&call, r#"{"ok":false,"delivery":"queued"}"#).is_none());
    assert!(subagent_status_line(&call, r#"{"ok":false,"pending":true}"#).is_none());
}

#[test]
fn a_run_action_identity_uses_the_subagent_label() {
    let call = subagent_call(r#"{"action":"run","task":"lint crate"}"#);
    let action = subagent_action(&call, SubagentActionState::Identity).expect("action");
    assert_eq!(action.label, "Subagent");
    assert_eq!(action.detail, "· lint crate");
}

#[test]
fn a_run_action_completed_claims_finish_with_the_task_preview() {
    let call = subagent_call(r#"{"action":"run","task":"lint crate"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Completed).expect("line");
    assert_eq!(line, "Subagent finished · lint crate");
}

#[test]
fn a_run_action_stopped_failed_uses_the_failed_label() {
    let call = subagent_call(r#"{"action":"run","task":"lint crate"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Stopped("Failed")).expect("line");
    assert_eq!(line, "Subagent failed · lint crate");
}

#[test]
fn a_run_action_stopped_busy_describes_the_child_being_busy() {
    let call = subagent_call(r#"{"action":"run","task":"lint crate"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Stopped("Busy")).expect("line");
    assert_eq!(line, "Subagent busy; message not sent · lint crate");
}

#[test]
fn command_schema_calls_have_no_subagent_action_projection() {
    let call = subagent_call(r#"{"command":{"inspect":{"id":"child-1","sections":["status"]}}}"#);
    assert!(subagent_action(&call, SubagentActionState::Active).is_none());
}

#[test]
fn non_subagent_tools_have_no_subagent_action_projection() {
    let call = ToolCall::local(
        ToolCallId::new("child").expect("id"),
        ToolName::new("read").expect("name"),
        r#"{"path":"README.md"}"#.into(),
    );
    assert!(subagent_action(&call, SubagentActionState::Active).is_none());
}

#[test]
fn feedback_projection_requires_a_message_action() {
    let call = subagent_call(r#"{"action":"run","task":"lint crate"}"#);
    assert!(format_subagent_plain_action(&call, SubagentActionState::Feedback(SteeringDelivery::Queued)).is_none());
}

#[test]
fn failure_labels_map_feedback_capacity_to_message_not_sent() {
    let call = subagent_call("{}");
    assert_eq!(
        subagent_failure_label(&call, r#"{"ok":false,"error_code":"feedback_capacity"}"#),
        "Message not sent to"
    );
}

#[test]
fn a_message_action_completed_claims_a_reply() {
    let call = subagent_call(r#"{"action":"message","agent":"Reviewer","message":"Check the diff"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Completed).expect("line");
    assert_eq!(line, "Reviewer replied · Check the diff");
}

#[test]
fn a_message_action_identity_uses_the_agent_name() {
    let call = subagent_call(r#"{"action":"message","agent":"Reviewer","message":"Check the diff"}"#);
    let action = subagent_action(&call, SubagentActionState::Identity).expect("action");
    assert_eq!(action.label, "Reviewer");
}

#[test]
fn a_run_action_pending_claims_still_running() {
    let call = subagent_call(r#"{"action":"run","task":"long task"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Pending).expect("line");
    assert_eq!(line, "Subagent still running · long task");
}

#[test]
fn a_run_action_stopped_interrupted_uses_the_interrupted_label() {
    let call = subagent_call(r#"{"action":"run","task":"long task"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Stopped("Interrupted")).expect("line");
    assert_eq!(line, "Subagent interrupted · long task");
}

#[test]
fn a_run_action_stopped_cancelled_uses_the_interrupted_label() {
    let call = subagent_call(r#"{"action":"run","task":"long task"}"#);
    let line = format_subagent_plain_action(&call, SubagentActionState::Stopped("Cancelled")).expect("line");
    assert_eq!(line, "Subagent interrupted · long task");
}

#[test]
fn failure_labels_map_operation_conflict_to_message_not_sent() {
    let call = subagent_call("{}");
    assert_eq!(
        subagent_failure_label(&call, r#"{"ok":false,"error_code":"operation_conflict"}"#),
        "Message not sent to"
    );
}

#[test]
fn failure_labels_map_override_after_create_to_message_not_sent() {
    let call = subagent_call("{}");
    assert_eq!(
        subagent_failure_label(&call, r#"{"ok":false,"error_code":"override_after_create"}"#),
        "Message not sent to"
    );
}

#[test]
fn configure_command_calls_have_no_subagent_action_projection() {
    let call = subagent_call(r#"{"command":{"configure":{"id":"child-1","model":"openai/gpt-5"}}}"#);
    assert!(subagent_action(&call, SubagentActionState::Active).is_none());
}

#[test]
fn lifecycle_command_calls_have_no_subagent_action_projection() {
    let call = subagent_call(r#"{"command":{"lifecycle":{"id":"child-1","action":"cancel"}}}"#);
    assert!(subagent_action(&call, SubagentActionState::Active).is_none());
}

#[test]
fn request_wrapped_message_actions_use_the_nested_agent_name() {
    let call = subagent_call(r#"{"request":{"action":"message","agent":"reviewer","message":"check auth"}}"#);
    let action = subagent_action(&call, SubagentActionState::Active).expect("action");
    assert_eq!(action.label, "reviewer working");
    assert_eq!(action.detail, "· check auth");
}

#[test]
fn a_run_action_with_an_empty_task_has_no_detail_suffix() {
    let call = subagent_call(r#"{"action":"run","task":""}"#);
    let action = subagent_action(&call, SubagentActionState::Active).expect("action");
    assert_eq!(action.label, "Subagent working");
    assert!(action.detail.is_empty());
}

#[test]
fn subagent_status_line_returns_none_for_non_json_output() {
    let call = subagent_call(r#"{"action":"run","task":"long task"}"#);
    assert!(subagent_status_line(&call, "not json").is_none());
}
