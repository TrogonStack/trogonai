use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{ModelId, ToolName, ToolStatus};

use super::*;

fn route(model: &str) -> ProviderSelection {
    ProviderSelection {
        provider: ProviderId::Gateway,
        model: ModelId::new(model).expect("model"),
    }
}

#[derive(Debug, thiserror::Error)]
#[error("test replay")]
struct TestReplayError;

fn noop_replay(
    replay: &ProviderReplay,
    _calls: &[ToolCall],
    _include_text: bool,
    _include_reasoning: bool,
) -> Result<Option<ProviderReplay>, TestReplayError> {
    Ok(Some(replay.clone()))
}

fn assistant(content: Option<&str>, calls: Vec<ToolCall>) -> Message {
    Message::Assistant {
        content: content.map(str::to_owned),
        tool_calls: calls,
        provider_replay: None,
        standalone_response: false,
    }
}

fn tool_result(id: &str, name: &str, content: &str) -> Message {
    Message::tool_result(
        ToolCallId::new(id).expect("id"),
        ToolName::new(name).expect("name"),
        content,
        ToolStatus::Success,
    )
}

fn terminal_call(id: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("id"),
        terminal_name(),
        arguments_json.to_owned(),
    )
}

fn shell_call(id: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("id"),
        shell_name(),
        arguments_json.to_owned(),
    )
}

fn subagent_call(id: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("id"),
        subagent_name(),
        arguments_json.to_owned(),
    )
}

fn is_terminal_executor(name: &str) -> bool {
    matches!(name, "shell" | "terminal")
}

#[test]
fn terminal_request_projection_unwraps_historical_shell_arguments() {
    let calls = vec![
        shell_call("missing-action", r#"{"request":{}}"#),
        shell_call(
            "atomic-keys",
            r#"{"request":{"action":"write","session_id":"terminal-a","input":{"keys":["enter"]}}}"#,
        ),
    ];
    let messages = vec![
        Message::user("keep user message"),
        assistant(Some("assistant"), calls.clone()),
        tool_result("atomic-keys", "shell", "keep result"),
    ];
    let projected =
        project_terminal_request_messages(true, true, &messages, is_terminal_executor, &route("test"), noop_replay)
            .expect("projection")
            .expect("changed");
    assert_eq!(projected[0].content(), Some("keep user message"));
    assert_eq!(projected[1].content(), Some("assistant"));
    assert_eq!(projected[1].tool_calls()[0].arguments_json, r#"{}"#);
    assert_eq!(
        projected[1].tool_calls()[1].arguments_json,
        r#"{"action":"write","session_id":"terminal-a","write":{"kind":"keys","keys":["enter"]}}"#
    );
    assert_eq!(projected[2].content(), Some("keep result"));
    assert_eq!(messages[1].tool_calls()[1].arguments_json, calls[1].arguments_json);

    let idempotent = project_terminal_request_messages(
        true,
        true,
        &projected,
        is_terminal_executor,
        &route("test"),
        noop_replay,
    )
    .expect("idempotent");
    assert!(idempotent.is_none());
    let ineligible = project_terminal_request_messages(
        false,
        true,
        &messages,
        is_terminal_executor,
        &route("test"),
        noop_replay,
    )
    .expect("ineligible");
    assert!(ineligible.is_none());
}

#[test]
fn mixed_legacy_terminal_batches_become_inert() {
    let calls = vec![
        terminal_call(
            "legacy-exec",
            r#"{"action":"exec","command":"printf ok","timeout_ms":1000}"#,
        ),
        terminal_call("legacy-start", r#"{"action":"start","command":"sleep 5"}"#),
    ];
    let messages = vec![
        assistant(None, calls.clone()),
        tool_result("legacy-exec", "terminal", "exit_code=0"),
        tool_result("legacy-start", "terminal", "session started"),
    ];
    let projected =
        project_terminal_request_messages(true, true, &messages, is_terminal_executor, &route("test"), noop_replay)
            .expect("projection")
            .expect("changed");
    assert!(projected[0].tool_calls().is_empty());
    assert_eq!(projected[1].role(), Role::Assistant);
    assert!(
        projected[1]
            .content()
            .unwrap()
            .contains("Prior terminal exec action completed")
    );
    assert_eq!(projected[2].role(), Role::Assistant);
    assert!(
        projected[2]
            .content()
            .unwrap()
            .contains("Prior terminal start action completed")
    );
    assert_eq!(messages[0].tool_calls()[0].name, terminal_name());
}

#[test]
fn legacy_request_projection_preserves_complete_surviving_exchanges() {
    let removed_terminal = terminal_call("removed", r#"{"action":"read","session_id":"missing"}"#);
    let retained = ToolCall::local(
        ToolCallId::new("retained").expect("id"),
        ToolName::new("read_file").expect("name"),
        "{}".to_owned(),
    );
    let second = ToolCall::local(
        ToolCallId::new("second").expect("id"),
        ToolName::new("read_file").expect("name"),
        "{}".to_owned(),
    );
    for removed_first in [false, true] {
        let calls = if removed_first {
            vec![removed_terminal.clone(), retained.clone(), second.clone()]
        } else {
            vec![retained.clone(), second.clone(), removed_terminal.clone()]
        };
        let messages = vec![
            assistant(None, calls.clone()),
            tool_result(calls[0].id.as_str(), calls[0].name.as_str(), "first result"),
            tool_result(calls[1].id.as_str(), calls[1].name.as_str(), "second result"),
            tool_result(calls[2].id.as_str(), calls[2].name.as_str(), "third result"),
            Message::user("next turn"),
        ];
        let projected =
            project_terminal_request_messages(true, true, &messages, is_terminal_executor, &route("test"), noop_replay)
                .expect("projection")
                .expect("changed");
        assert_eq!(projected[0].tool_calls().len(), 2);
        assert_eq!(projected[0].tool_calls()[0].id.as_str(), "retained");
        assert_eq!(projected[1].role(), Role::Tool);
        assert_eq!(projected[1].tool_call_id().unwrap().as_str(), "retained");
        assert_eq!(projected[2].role(), Role::Tool);
        assert_eq!(projected[2].tool_call_id().unwrap().as_str(), "second");
        assert_eq!(projected[3].role(), Role::Assistant);
        assert!(
            projected[3]
                .content()
                .unwrap()
                .contains(if removed_first { "first result" } else { "third result" })
        );
        assert_eq!(projected[4].content(), Some("next turn"));

        let mut invalid = messages.clone();
        if let Message::ToolResult { tool_call_id, .. } = &mut invalid[1] {
            *tool_call_id = ToolCallId::new("unmatched").expect("id");
        }
        assert!(matches!(
            project_terminal_request_messages::<TestReplayError>(
                true,
                true,
                &invalid,
                is_terminal_executor,
                &route("test"),
                noop_replay,
            ),
            Err(ToolHistoryProjectionError::InvalidToolHistoryProjection)
        ));
    }
}

#[test]
fn non_object_subagent_calls_keep_their_exchange() {
    let calls = vec![
        subagent_call("rejected", "[]"),
        ToolCall::local(
            ToolCallId::new("valid").expect("id"),
            ToolName::new("read_file").expect("name"),
            r#"{"path":"file"}"#.to_owned(),
        ),
    ];
    let messages = vec![
        assistant(None, calls.clone()),
        tool_result("rejected", "subagent", "not executed"),
        tool_result("valid", "read_file", "contents"),
    ];
    let projected = project_subagent_request_messages(true, true, &messages, &route("test"), noop_replay)
        .expect("projection")
        .unwrap_or_else(|| messages.clone());
    assert_eq!(projected[0].tool_calls().len(), 2);
    assert_eq!(projected[0].tool_calls()[0].id.as_str(), "rejected");
    assert_eq!(projected[0].tool_calls()[0].arguments_json, "[]");
    assert_eq!(projected[1].role(), Role::Tool);
    assert_eq!(projected[1].content(), Some("not executed"));
}

#[test]
fn subagent_history_makes_removed_manager_actions_inert() {
    let calls = vec![subagent_call(
        "legacy-create",
        r#"{"command":{"create":{"name":"worker","mode":"persistent","prompt":"do it"}}}"#,
    )];
    let messages = vec![
        assistant(None, calls),
        tool_result("legacy-create", "subagent", "created"),
    ];
    let projected = project_subagent_request_messages(true, true, &messages, &route("test"), noop_replay)
        .expect("projection")
        .expect("changed");
    assert!(projected[0].tool_calls().is_empty());
    assert_eq!(projected[1].role(), Role::Assistant);
    assert!(
        projected[1]
            .content()
            .unwrap()
            .contains("Prior subagent create action completed")
    );
}

#[test]
fn a_request_sent_inside_command_is_kept_and_unwrapped_in_history() {
    let calls = vec![subagent_call(
        "nested",
        r#"{"command":{"request":{"action":"run","task":"sum parts/east.txt"}}}"#,
    )];
    let messages = vec![assistant(None, calls), tool_result("nested", "subagent", "437")];
    let projected = project_subagent_request_messages(true, true, &messages, &route("test"), noop_replay)
        .expect("projection")
        .expect("changed");
    assert_eq!(
        projected[0].tool_calls().len(),
        1,
        "the call is kept, not dropped as inert"
    );
    assert_eq!(
        projected[0].tool_calls()[0].arguments_json,
        r#"{"request":{"action":"run","task":"sum parts/east.txt"}}"#
    );
    assert_eq!(projected[1].content(), Some("437"));
}
