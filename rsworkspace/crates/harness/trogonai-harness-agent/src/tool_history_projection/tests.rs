use trogonai_harness_types::ToolName;

use super::*;

fn assistant_call(id: &str, name: &str, arguments_json: &str) -> Message {
    Message::assistant(
        None,
        vec![ToolCall::local(
            ToolCallId::new(id).expect("id"),
            ToolName::new(name).expect("name"),
            arguments_json.to_owned(),
        )],
    )
}

#[test]
fn read_tool_result_projection_wraps_flat_arguments_once() {
    let source = vec![assistant_call(
        "t-read",
        "read_tool_result",
        r#"{"handle":"abc","offset":0,"limit":10}"#,
    )];
    let projected = project_read_tool_result_request_messages(true, &source).expect("projection");
    assert!(projected[0].tool_calls()[0].arguments_json.contains("\"request\""));
}

#[test]
fn subagent_projection_keeps_pending_delivery_and_drops_legacy_metadata() {
    let projected = project_subagent_result_content(
        r#"{"ok":true,"result":"queued","error_code":null,"pending":true,"delivery":"queued","legacy_worker":9}"#,
    )
    .expect("legacy metadata requires projection");
    let value: serde_json::Value = serde_json::from_str(&projected).expect("json");
    assert_eq!(value["pending"], true);
    assert_eq!(value["delivery"], "queued");
    assert!(value.get("legacy_worker").is_none());
}

#[test]
fn legacy_and_subagent_history_calls_are_found_by_assistant_anchor() {
    let legacy = LegacyTerminalCall {
        assistant_index: 1,
        id: ToolCallId::new("term-1").expect("id"),
        action: "exec".to_owned(),
        mapped: true,
    };
    assert_eq!(
        find_legacy_call(std::slice::from_ref(&legacy), Some(1), &legacy.id),
        Some(&legacy)
    );

    let subagent = SubagentHistoryCall {
        assistant_index: 2,
        id: ToolCallId::new("sub-1").expect("id"),
        action: "managed".to_owned(),
        disposition: SubagentHistoryDisposition::Current,
    };
    assert_eq!(
        find_subagent_history_call(std::slice::from_ref(&subagent), Some(2), &subagent.id),
        Some(&subagent)
    );
}
