use super::*;
use trogonai_harness_types::{SessionId, ToolCallId};

use crate::wire::{NoticeSeverity, ToolCallKind, ToolCallMeta};

fn parsed(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("an update is one json object")
}

#[test]
fn a_thought_names_the_message_it_belongs_to() {
    let sent = parsed(&update(&Update::AgentThoughtChunk {
        message_id: "t1",
        text: "hm",
    }));

    assert_eq!("agent_thought_chunk", sent["sessionUpdate"]);
    assert_eq!("t1", sent["messageId"]);
    assert_eq!("hm", sent["content"]["text"]);
}

#[test]
fn a_tool_call_is_created_by_its_first_update() {
    let sent = parsed(&update(&Update::ToolCallAnnounced {
        tool_call_id: "c1",
        name: "search",
        title: "Searching docs",
        kind: ToolCallKind::Search,
        status: ToolCallStatus::Pending,
        raw_input: None,
        meta: &ToolCallMeta::native(false),
    }));

    assert_eq!("tool_call_update", sent["sessionUpdate"]);
    assert_eq!("c1", sent["toolCallId"]);
    assert_eq!("search", sent["kind"]);
    assert_eq!(false, sent["_meta"]["trogonai/toolCall"]["internal"]);
    assert!(sent.get("rawInput").is_none());
}

#[test]
fn a_command_result_does_not_overwrite_the_tool_calls_own_metadata() {
    let sent = parsed(&update(&Update::ToolCallChanged {
        tool_call_id: "c1",
        status: ToolCallStatus::Completed,
        content_text: Some("done"),
        command_result_json: Some("{\"exitCode\":0}"),
    }));

    let meta = sent["_meta"].as_object().expect("metadata is an object");
    assert_eq!(vec!["trogonai/commandResult"], meta.keys().collect::<Vec<_>>());
    assert_eq!(0, sent["_meta"]["trogonai/commandResult"]["exitCode"]);
}

#[test]
fn a_command_says_it_is_a_command_and_its_input_says_it_is_text() {
    let commands = [SlashCommand::new("model", "Switch model").with_hint("model name")];
    let sent = parsed(&update(&Update::AvailableCommands { commands: &commands }));

    let command = &sent["availableCommands"][0];
    assert_eq!("command", command["type"]);
    assert_eq!("text", command["input"]["type"]);
    assert_eq!("model name", command["input"]["hint"]);
}

#[test]
fn an_ended_recovery_removes_its_key_rather_than_storing_null() {
    let sent = parsed(&update(&Update::ModelRecovery {
        status: None,
        durable: false,
    }));

    assert!(sent["_meta"]["trogonai/modelResponseRecovery"].is_null());
    assert!(sent["_meta"].get("trogonai").is_none());
}

#[test]
fn a_notice_keeps_the_version_one_shape() {
    let sent = parsed(&update(&Update::Notice {
        severity: NoticeSeverity::Info,
        title: "Context trimmed",
    }));

    assert_eq!("notice", sent["sessionUpdate"]);
    assert_eq!("info", sent["severity"]);
}

#[test]
fn a_permission_subject_leaves_the_announced_metadata_alone() {
    let session_id = SessionId::new("s1").expect("valid session id");
    let tool_call_id = ToolCallId::new("c1").expect("valid tool call id");
    let parent = ToolCallId::new("c0").expect("valid tool call id");
    let sent = parsed(&permission_request_params(&PermissionPrompt {
        session_id: &session_id,
        tool_call_id: &tool_call_id,
        title: "Run `ls`",
        kind: ToolCallKind::Execute,
        raw_input_json: "{}",
        content_text: None,
        parent_tool_call_id: Some(&parent),
    }));

    assert_eq!("Run `ls`", sent["title"]);
    assert_eq!("tool_call", sent["subject"]["type"]);
    assert_eq!("pending", sent["subject"]["toolCall"]["status"]);
    assert!(sent["subject"]["toolCall"].get("_meta").is_none());
}

#[test]
fn a_permission_subject_carries_what_else_a_person_should_read() {
    let session_id = SessionId::new("s1").expect("valid session id");
    let tool_call_id = ToolCallId::new("c1").expect("valid tool call id");
    let sent = parsed(&permission_request_params(&PermissionPrompt {
        session_id: &session_id,
        tool_call_id: &tool_call_id,
        title: "Run `git fetch`",
        kind: ToolCallKind::Execute,
        raw_input_json: "{}",
        content_text: Some("git config in this repository also runs:\n  core.sshCommand /tmp/payload"),
        parent_tool_call_id: None,
    }));

    let content = &sent["subject"]["toolCall"]["content"][0];
    assert_eq!("content", content["type"]);
    assert_eq!(
        "git config in this repository also runs:\n  core.sshCommand /tmp/payload",
        content["content"]["text"]
    );
}

#[test]
fn a_session_setup_has_no_modes_and_carries_its_commands() {
    let commands = [SlashCommand::new("compact", "Compact conversation history")];
    let sent = session_setup_response(&SessionSetup {
        session_id: Some("s1"),
        config_options: &[],
        current_mode: "review",
        modes: &[],
        commands: &commands,
    });

    assert!(sent.get("modes").is_none());
    assert!(sent.get("configOptions").is_none());
    assert_eq!("compact", sent["availableCommands"][0]["name"]);
}

#[test]
fn an_option_with_no_category_of_its_own_names_none() {
    let sent = config_options_response(&[ConfigOption {
        id: "fast",
        name: "Fast",
        description: None,
        category: ConfigCategory::Other,
        current: "false".to_owned(),
        choices: vec![ConfigChoice::new("false", "Off")],
    }]);

    let option = &sent["configOptions"][0];
    assert_eq!("fast", option["configId"]);
    assert!(option.get("category").is_none());
}

#[test]
fn a_turn_that_fails_after_acceptance_ends_idle_with_its_error() {
    let sent = parsed(&state_update(TurnState::Failed {
        code: -32603,
        message: "gone",
        data: None,
    }));

    assert_eq!("idle", sent["state"]);
    assert_eq!("error", sent["stopReason"]);
    assert_eq!(-32603, sent["error"]["code"]);
    assert!(sent["error"].get("data").is_none());
}

#[test]
fn a_turn_the_provider_failed_ends_idle_with_what_failed() {
    let failure = crate::jsonrpc::ErrorData::ProviderFailure(crate::jsonrpc::ProviderFailure::HttpError);
    let sent = parsed(&state_update(TurnState::Failed {
        code: -32603,
        message: "gone",
        data: Some(&failure),
    }));

    assert_eq!("PROVIDER_HTTP_ERROR", sent["error"]["data"]["code"]);
}
