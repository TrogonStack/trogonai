use super::*;
use trogonai_harness_types::{ToolCallId, ToolName};

#[test]
fn historical_model_inputs_still_normalize_every_atomic_write_payload() {
    let cases = [
        (
            r#"{"action":"write","session_id":"terminal-a","write":{"kind":"text","text":"hello"}}"#,
            r#"{"request":{"action":"write","session_id":"terminal-a","input":{"text":"hello"}}}"#,
        ),
        (
            r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#,
            r#"{"request":{"action":"write","session_id":"terminal-a","input":{"keys":["enter"]}}}"#,
        ),
        (
            r#"{"action":"write","session_id":"terminal-a","write":{"kind":"controls","controls":[108]}}"#,
            r#"{"request":{"action":"write","session_id":"terminal-a","input":{"controls":[108]}}}"#,
        ),
        (
            r#"{"action":"write","session_id":"terminal-a","write":{"kind":"paste","text":"large"}}"#,
            r#"{"request":{"action":"write","session_id":"terminal-a","input":{"paste":"large"}}}"#,
        ),
    ];
    for (internal, model) in cases {
        assert!(project_terminal_request_arguments(internal).is_none());
        let normalized = project_terminal_request_arguments(model).unwrap_or_else(|| panic!("normalize {model}"));
        assert_eq!(normalized, internal);
    }
}

#[test]
fn historical_null_leases_are_elided_during_projection() {
    let input = r#"{"request":{"action":"write","session_id":"terminal-a","lease":null,"input":{"keys":["enter"]}}}"#;
    let projected = project_terminal_request_arguments(input).expect("project");
    assert_eq!(
        projected,
        r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#
    );
}

#[test]
fn historical_textual_null_leases_are_elided_during_projection() {
    let input = r#"{"request":{"action":"write","session_id":"terminal-a","lease":"null","input":{"keys":["enter"]}}}"#;
    let projected = project_terminal_request_arguments(input).expect("project");
    assert!(!projected.contains("lease"));
}

#[test]
fn historical_explicit_leases_survive_projection() {
    let input = r#"{"request":{"action":"write","session_id":"terminal-a","lease":"use","input":{"keys":["enter"]}}}"#;
    let projected = project_terminal_request_arguments(input).expect("project");
    assert!(projected.contains(r#""lease":"use""#));
}

#[test]
fn read_tool_result_projection_wraps_flat_objects() {
    assert_eq!(
        project_read_tool_result_arguments(r#"{"action":"list"}"#),
        Some(r#"{"request":{"action":"list"}}"#.to_owned())
    );
    assert!(project_read_tool_result_arguments(r#"{"request":{"action":"list"}}"#).is_none());
}

#[test]
fn legacy_terminal_actions_are_recognized_and_unknown_ones_are_named() {
    assert_eq!(
        legacy_terminal_action(r#"{"action":"exec","command":"ls"}"#),
        Some("exec")
    );
    assert_eq!(legacy_terminal_action(r#"{"action":"nope"}"#), Some("unknown"));
    assert!(legacy_terminal_action("not json").is_none());
}

#[test]
fn legacy_exec_arguments_project_to_shell_run() {
    assert_eq!(
        project_legacy_terminal_exec_arguments(r#"{"action":"exec","command":":","cwd":"/tmp","timeout_ms":1000}"#),
        Some(r#"{"action":"run","command":":","cwd":"/tmp","timeout_ms":1000}"#.to_owned())
    );
    assert!(project_legacy_terminal_exec_arguments(r#"{"action":"write"}"#).is_none());
}

#[test]
fn shell_write_lease_session_id_is_read_from_write_calls() {
    assert_eq!(
        shell_write_lease_session_id(
            r#"{"action":"write","session_id":"shell-one","input":{"kind":"text","text":"input"}}"#
        ),
        Ok(Some("shell-one".to_owned()))
    );
    assert_eq!(shell_write_lease_session_id(r#"{"action":"list"}"#), Ok(None));
}

#[test]
fn shell_write_lease_session_id_rejects_malformed_write_arguments() {
    assert_eq!(
        shell_write_lease_session_id(r#"{"action":"write"}"#),
        Err(InvalidShellWriteLeaseInput)
    );
    assert_eq!(
        shell_write_lease_session_id(r#"{"action":"write","session_id":""}"#),
        Err(InvalidShellWriteLeaseInput)
    );
    assert_eq!(
        shell_write_lease_session_id("not json"),
        Err(InvalidShellWriteLeaseInput)
    );
}

fn terminal_call(id: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("id"),
        ToolName::new("terminal").expect("name"),
        arguments_json.to_owned(),
    )
}

fn is_native_terminal(name: &str) -> bool {
    name == "terminal"
}

#[test]
fn terminal_request_normalization_unwraps_only_exact_eligible_native_calls() {
    let wrapped = r#"{"request":{"action":"exec","command":"printf ok"}}"#;
    let calls = [
        ToolCall::provider_executed(
            ToolCallId::new("terminal-call").expect("id"),
            ToolName::new("terminal").expect("name"),
            wrapped.to_owned(),
            "provider-result".to_owned(),
        )
        .announced_as(ToolCallId::new("provisional-terminal").expect("id")),
        ToolCall::local(
            ToolCallId::new("other-call").expect("id"),
            ToolName::new("read_file").expect("name"),
            r#"{"path":"README.md"}"#.to_owned(),
        ),
    ];
    let normalized = normalize_terminal_request_tool_calls(true, &calls, is_native_terminal).expect("changed");
    assert_eq!(
        normalized[0].arguments_json,
        r#"{"action":"exec","command":"printf ok"}"#
    );
    assert_eq!(normalized[0].id, calls[0].id);
    assert_eq!(normalized[0].provisional_id, calls[0].provisional_id);
    assert_eq!(normalized[0].provenance, calls[0].provenance);
    assert_eq!(normalized[1].arguments_json, calls[1].arguments_json);

    let inferred_write = [terminal_call(
        "inferred-write",
        r#"{"request":{"action":"write","session_id":"terminal-a","input":{"keys":["enter"]}}}"#,
    )];
    let normalized = normalize_terminal_request_tool_calls(true, &inferred_write, is_native_terminal).expect("changed");
    assert_eq!(
        normalized[0].arguments_json,
        r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#
    );

    let semantic_null_writes = [
        terminal_call(
            "null-lease-write",
            r#"{"request":{"action":"write","session_id":"terminal-a","lease":null,"input":{"keys":["enter"]}}}"#,
        ),
        terminal_call(
            "textual-null-lease-write",
            r#"{"request":{"action":"write","session_id":"terminal-a","lease":"null","input":{"keys":["enter"]}}}"#,
        ),
    ];
    let normalized =
        normalize_terminal_request_tool_calls(true, &semantic_null_writes, is_native_terminal).expect("changed");
    for call in &normalized {
        assert_eq!(
            call.arguments_json,
            r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#
        );
    }

    let invalid_input = [terminal_call(
        "invalid-input",
        r#"{"request":{"action":"write","session_id":"terminal-a","input":{"text":"x","keys":["enter"]}}}"#,
    )];
    let normalized = normalize_terminal_request_tool_calls(true, &invalid_input, is_native_terminal).expect("changed");
    assert_eq!(
        normalized[0].arguments_json,
        r#"{"action":"write","session_id":"terminal-a","input":{"text":"x","keys":["enter"]}}"#
    );

    assert!(normalize_terminal_request_tool_calls(false, &calls, is_native_terminal).is_none());
    assert!(normalize_terminal_request_tool_calls(true, &calls, |_| false).is_none());

    let non_exact = [terminal_call(
        "non-exact",
        r#"{"request":{"action":"exec","command":"true"},"extra":true}"#,
    )];
    assert!(normalize_terminal_request_tool_calls(true, &non_exact, is_native_terminal).is_none());

    let malformed = [ToolCall::local(
        ToolCallId::new("malformed").expect("id"),
        ToolName::new("terminal").expect("name"),
        "{".to_owned(),
    )];
    assert!(normalize_terminal_request_tool_calls(true, &malformed, is_native_terminal).is_none());
}
