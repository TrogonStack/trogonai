use std::time::Duration;

#[cfg(test)]
use trogonai_harness_text::base64;
use trogonai_harness_types::{Attempt, ModelFailureDiagnostic, PausedRecovery, RetryProgress};

use super::*;
use trogonai_harness_types::{SessionId, ToolCallId};

#[test]
fn every_session_response_is_spelled_the_way_version_one_always_spelled_it() {
    let options = [
        ConfigOption {
            id: "mode",
            name: "Session Mode",
            description: Some("Controls how the agent requests permission"),
            category: ConfigCategory::Mode,
            current: "review".to_owned(),
            choices: vec![ConfigChoice {
                value: "review".to_owned(),
                name: "Review".to_owned(),
                description: Some("Asks first".to_owned()),
                permission_mode: Some("ask".to_owned()),
            }],
        },
        ConfigOption {
            id: "fast",
            name: "Fast",
            description: None,
            category: ConfigCategory::Other,
            current: "false".to_owned(),
            choices: vec![ConfigChoice::new("false", "Off"), ConfigChoice::new("true", "On")],
        },
    ];
    let modes = [ModeSummary {
        id: "review".to_owned(),
        name: "Review".to_owned(),
        description: "Asks first".to_owned(),
    }];
    let commands = [
        SlashCommand {
            name: "compact",
            description: "Compact conversation history",
            input_hint: None,
        },
        SlashCommand {
            name: "model",
            description: "Switch model",
            input_hint: Some("model name"),
        },
    ];
    let rendered = [
        session_setup_response(&SessionSetup {
            session_id: Some("s1"),
            config_options: &options,
            current_mode: "review",
            modes: &modes,
            commands: &commands,
        })
        .to_string(),
        session_setup_response(&SessionSetup {
            session_id: None,
            config_options: &[],
            current_mode: "review",
            modes: &modes,
            commands: &commands,
        })
        .to_string(),
        config_options_response(&options[1..]).to_string(),
        session_list_response(&[SessionSummary {
            session_id: "s1".to_owned(),
            cwd: "/work/project".to_owned(),
            updated_at: "2026-01-02T03:04:05Z".to_owned(),
        }])
        .to_string(),
        session_list_response(&[]).to_string(),
        update(&Update::AvailableCommands { commands: &commands }),
    ]
    .map(|one| one + "\n")
    .concat();
    assert_eq!(
        rendered,
        include_str!("../../../tests/fixtures/acp-v1-session-responses.jsonl")
    );
}

#[test]
fn every_turn_frame_is_spelled_the_way_version_one_always_spelled_it() {
    let session_id = SessionId::new("s1").expect("valid session id");
    let tool_call_id = ToolCallId::new("c1").expect("valid tool call id");
    let parent = ToolCallId::new("c0").expect("valid tool call id");
    let asked = PermissionPrompt {
        session_id: &session_id,
        tool_call_id: &tool_call_id,
        title: "Run `ls`",
        kind: ToolCallKind::Execute,
        raw_input_json: "{\"command\":\"ls\"}",
        content_text: None,
        parent_tool_call_id: None,
    };
    let usage = ProviderUsage {
        input_tokens: Some(10),
        output_tokens: Some(4),
        cache_read_tokens: None,
        cache_write_tokens: Some(1),
        reasoning_tokens: None,
        charged_micros: None,
    };
    let mut rendered: Vec<String> = [
        StopReason::EndTurn,
        StopReason::Cancelled,
        StopReason::MaxOutputTokens,
        StopReason::MaxModelTurns,
        StopReason::Refused,
    ]
    .into_iter()
    .map(|reason| prompt_response(reason, None))
    .collect();
    rendered.push(prompt_response(StopReason::EndTurn, Some(usage)));
    rendered.push(prompt_response(StopReason::EndTurn, Some(ProviderUsage::default())));
    rendered.push(permission_request_params(&asked));
    rendered.push(permission_request_params(&PermissionPrompt {
        parent_tool_call_id: Some(&parent),
        ..asked
    }));
    let rendered = rendered.into_iter().map(|one| one + "\n").collect::<String>();
    assert_eq!(
        rendered,
        include_str!("../../../tests/fixtures/acp-v1-turn-frames.jsonl")
    );
}

#[test]
fn every_update_is_spelled_the_way_version_one_always_spelled_it() {
    let input = serde_json::json!({"path": "a.rs"});
    let meta = ToolCallMeta::mcp("docs".to_owned(), "search".to_owned());
    let rendered = [
        Update::AgentMessageChunk {
            message_id: "m1",
            text: "hi",
        },
        Update::AgentThoughtChunk {
            message_id: "m3",
            text: "hm",
        },
        Update::UserMessageChunk {
            message_id: "m2",
            text: "go",
        },
        Update::Notice {
            severity: NoticeSeverity::Info,
            title: "Context trimmed",
        },
        Update::ToolCallAnnounced {
            tool_call_id: "c1",
            name: "search",
            title: "Searching docs",
            kind: ToolCallKind::Search,
            status: ToolCallStatus::Pending,
            raw_input: Some(&input),
            meta: &meta,
        },
        Update::ToolCallChanged {
            tool_call_id: "c1",
            status: ToolCallStatus::Completed,
            content_text: Some("done"),
            command_result_json: Some("{\"exitCode\":0}"),
        },
        Update::AvailableCommands { commands: &[] },
        Update::SessionInfo {
            title: "Fix the parser",
            updated_at: "2026-01-02T03:04:05Z",
        },
        Update::Usage { used: 8, size: 128_000 },
        Update::ModelRecovery {
            status: None,
            durable: false,
        },
    ]
    .map(|one| update(&one) + "\n")
    .concat();
    assert_eq!(rendered, include_str!("../../../tests/fixtures/acp-v1-updates.jsonl"));
}

/// The rendered text, parsed back, so a test asserts about fields rather
/// than about where a substring happened to land.
fn parsed(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("every renderer here produces one JSON value")
}

#[test]
fn a_chunk_of_what_the_model_said_is_one_text_block() {
    assert_eq!(
        agent_message_chunk("r-message", "Hello world"),
        "{\"sessionUpdate\":\"agent_message_chunk\",\"messageId\":\"r-message\",\"content\":{\"type\":\"text\",\"text\":\"Hello world\"}}"
    );
}

#[test]
fn a_notice_is_an_acp_v1_notice_update() {
    assert_eq!(
        notice(NoticeSeverity::Info, "A \"quoted\" title"),
        "{\"sessionUpdate\":\"notice\",\"severity\":\"info\",\"title\":\"A \\\"quoted\\\" title\"}"
    );
}

#[test]
fn a_chunk_carrying_a_quote_stays_one_json_value() {
    let rendered = parsed(&user_message_chunk("s-message", "say \"hi\"\nplease"));

    assert_eq!(rendered["update"], serde_json::Value::Null);
    assert_eq!(rendered["messageId"], "s-message");
    assert_eq!(rendered["content"]["text"], "say \"hi\"\nplease");
}

#[test]
fn a_thought_chunk_names_the_thought_it_belongs_to() {
    let rendered = parsed(&agent_thought_chunk("t-thought", "considering"));

    assert_eq!(rendered["sessionUpdate"], "agent_thought_chunk");
    assert_eq!(rendered["content"]["text"], "considering");
    assert_eq!(rendered["messageId"], "t-thought");
}

#[test]
fn an_image_chunk_is_base64_under_the_same_message_id() {
    let rendered = parsed(&user_image_chunk("message-3", "image/png", b"\x89PNG"));

    assert_eq!(rendered["sessionUpdate"], "user_message_chunk");
    assert_eq!(rendered["messageId"], "message-3");
    assert_eq!(rendered["content"]["type"], "image");
    assert_eq!(rendered["content"]["mimeType"], "image/png");
    assert_eq!(
        rendered["content"]["data"],
        base64::encode(b"\x89PNG"),
        "the bytes ride as standard base64, not as a JSON string of raw bytes"
    );
}

#[test]
fn a_tool_call_names_itself_its_kind_and_its_state() {
    let raw_input = serde_json::json!({"path":"README.md"});
    let rendered = parsed(&tool_call(
        "q-call01",
        "read_file",
        "Reading file",
        ToolCallKind::Read,
        ToolCallStatus::Pending,
        Some(&raw_input),
        &ToolCallMeta::default(),
    ));

    assert_eq!(rendered["toolCallId"], "q-call01");
    assert_eq!(rendered["name"], "read_file");
    assert_eq!(rendered["title"], "Reading file");
    assert_eq!(rendered["kind"], "read");
    assert_eq!(rendered["status"], "pending");
    assert_eq!(rendered["rawInput"]["path"], "README.md");
    let meta = &rendered["_meta"]["trogonai"]["toolCall"];
    assert_eq!(meta["internal"], false);
    assert!(meta.get("mcp").is_none());
}

#[test]
fn a_tool_call_separates_mcp_server_and_tool_identity() {
    let rendered = parsed(&tool_call(
        "call_mcp",
        "mcp_mini_browser_eval",
        "Evaluate JavaScript",
        ToolCallKind::Other,
        ToolCallStatus::Pending,
        None,
        &ToolCallMeta::mcp("mini".to_owned(), "browser_eval".to_owned()),
    ));

    assert_eq!(rendered["title"], "Evaluate JavaScript");
    let meta = &rendered["_meta"]["trogonai"]["toolCall"];
    assert_eq!(meta["internal"], false);
    assert_eq!(meta["mcp"]["server"], "mini");
    assert_eq!(meta["mcp"]["tool"], "browser_eval");
}

#[test]
fn a_delegated_tool_call_names_the_call_that_delegated_it() {
    let parent = ToolCallId::new("call_subagent").expect("a call id");
    let rendered = parsed(&tool_call(
        "call_child",
        "bash",
        "Run `ls`",
        ToolCallKind::Execute,
        ToolCallStatus::Pending,
        None,
        &ToolCallMeta::native(false).delegated_by(parent),
    ));

    let meta = &rendered["_meta"]["trogonai"]["toolCall"];
    assert_eq!(meta["parentToolCallId"], "call_subagent");
    assert_eq!(meta["internal"], false);
}

#[test]
fn a_call_nobody_delegated_names_no_parent() {
    let rendered = parsed(&tool_call(
        "call_root",
        "bash",
        "Run `ls`",
        ToolCallKind::Execute,
        ToolCallStatus::Pending,
        None,
        &ToolCallMeta::native(false),
    ));

    assert!(
        rendered["_meta"]["trogonai"]["toolCall"]
            .get("parentToolCallId")
            .is_none()
    );
}

#[test]
fn a_tool_call_flags_trogonais_own_internal_steps() {
    let rendered = parsed(&tool_call(
        "call_internal",
        "capability_search",
        "Searching capabilities",
        ToolCallKind::Search,
        ToolCallStatus::Pending,
        None,
        &ToolCallMeta::native(true),
    ));

    assert_eq!(rendered["_meta"]["trogonai"]["toolCall"]["internal"], true);
}

#[test]
fn a_tool_call_update_omits_content_when_there_is_none() {
    let with_text = parsed(&tool_call_update(
        "q-call02",
        ToolCallStatus::Completed,
        Some("File written successfully"),
        None,
    ));
    let without = parsed(&tool_call_update("call_003", ToolCallStatus::InProgress, None, None));

    assert_eq!(with_text["content"][0]["content"]["text"], "File written successfully");
    assert_eq!(without["status"], "in_progress");
    assert!(
        without.get("content").is_none(),
        "an update with nothing to show carries no content array at all"
    );
}

#[test]
fn a_command_result_rides_alongside_the_text_rather_than_inside_it() {
    let rendered = parsed(&tool_call_update(
        "q-call02",
        ToolCallStatus::Completed,
        Some("exit_code=0\n<stdout>\nok\n</stdout>\n"),
        Some(r#"{"kind":"foreground","exit_code":0}"#),
    ));

    assert_eq!(rendered["sessionUpdate"], "tool_call_update");
    let result = &rendered["_meta"]["trogonai"]["commandResult"];
    assert_eq!(result["kind"], "foreground");
    assert_eq!(result["exit_code"], 0);
    assert!(rendered.get("command_result").is_none());
    assert!(rendered.get("content").is_some());
}

#[test]
fn the_initialize_response_states_the_version_and_what_this_agent_can_do() {
    let rendered = parsed(&initialize_response("0.1.2", true, SessionMethods::ALL));
    let capabilities = &rendered["agentCapabilities"];

    assert_eq!(rendered["protocolVersion"], 1);
    assert_eq!(rendered["agentInfo"]["name"], "trogonai");
    assert_eq!(rendered["agentInfo"]["version"], "0.1.2");
    assert_eq!(capabilities["loadSession"], true);
    assert_eq!(capabilities["promptCapabilities"]["image"], true);
    assert_eq!(capabilities["promptCapabilities"]["embeddedContext"], true);
    assert_eq!(capabilities["mcpCapabilities"]["http"], true);
    assert_eq!(capabilities["mcpCapabilities"]["sse"], true);
    assert!(capabilities["sessionCapabilities"]["list"].is_object());
    assert!(capabilities["sessionCapabilities"]["resume"].is_object());
    assert!(capabilities["sessionCapabilities"]["close"].is_object());
    assert_eq!(rendered["authMethods"], serde_json::json!([]));
}

#[test]
fn a_session_method_that_does_not_answer_is_left_out_of_what_is_advertised() {
    let rendered = parsed(&initialize_response(
        "0.1.2",
        true,
        SessionMethods {
            load: true,
            list: true,
            status: false,
            resume: false,
            close: false,
        },
    ));
    let capabilities = &rendered["agentCapabilities"];
    assert_eq!(capabilities["loadSession"], true);
    assert_eq!(capabilities["sessionCapabilities"], serde_json::json!({"list": {}}));

    let nothing = parsed(&initialize_response("0.1.2", true, SessionMethods::NONE));
    assert_eq!(nothing["agentCapabilities"]["loadSession"], false);
    assert_eq!(
        nothing["agentCapabilities"]["sessionCapabilities"],
        serde_json::json!({})
    );
}

#[test]
fn initialize_without_image_prompts_says_so() {
    let rendered = parsed(&initialize_response("0.1.2", false, SessionMethods::ALL));

    assert_eq!(rendered["agentCapabilities"]["promptCapabilities"]["image"], false);
}

#[test]
fn a_prompt_answer_says_only_why_it_stopped() {
    assert_eq!(
        prompt_response(StopReason::EndTurn, None),
        "{\"stopReason\":\"end_turn\"}"
    );
    assert_eq!(stop_reason_wire_name(StopReason::Cancelled), "cancelled");
    assert_eq!(stop_reason_wire_name(StopReason::MaxOutputTokens), "max_tokens");
    assert_eq!(stop_reason_wire_name(StopReason::MaxModelTurns), "max_turn_requests");
    assert_eq!(stop_reason_wire_name(StopReason::Refused), "refusal");
}

#[test]
fn a_prompt_answer_with_usage_omits_halves_the_provider_did_not_report() {
    let usage = ProviderUsage {
        input_tokens: Some(10),
        output_tokens: Some(4),
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: Some(2),
        charged_micros: None,
    };
    let rendered = parsed(&prompt_response(StopReason::EndTurn, Some(usage)));

    assert_eq!(rendered["stopReason"], "end_turn");
    let usage = &rendered["_meta"]["trogonai"]["usage"];
    assert_eq!(usage["inputTokens"], 10);
    assert_eq!(usage["outputTokens"], 4);
    assert_eq!(usage["reasoningTokens"], 2);
    assert!(usage.get("cacheReadTokens").is_none());
    assert!(usage.get("cacheWriteTokens").is_none());
}

#[test]
fn a_prompt_answer_carries_the_draft_acp_usage_member_clients_read() {
    let usage = ProviderUsage {
        input_tokens: Some(10),
        output_tokens: Some(4),
        cache_read_tokens: Some(6),
        cache_write_tokens: None,
        reasoning_tokens: Some(2),
        charged_micros: None,
    };
    let rendered = prompt_response(StopReason::EndTurn, Some(usage));

    let response: agent_client_protocol_schema::v1::PromptResponse =
        serde_json::from_str(&rendered).expect("the answer parses as an ACP prompt response");
    let mut expected = agent_client_protocol_schema::v1::Usage::new(14, 4, 4);
    expected.thought_tokens = Some(2);
    expected.cached_read_tokens = Some(6);
    assert_eq!(response.usage, Some(expected));
}

#[test]
fn a_prompt_answer_leaves_out_the_draft_usage_member_when_a_required_half_is_missing() {
    let usage = ProviderUsage {
        input_tokens: Some(10),
        ..ProviderUsage::default()
    };
    let rendered = parsed(&prompt_response(StopReason::EndTurn, Some(usage)));

    assert!(rendered.get("usage").is_none());
    assert_eq!(rendered["_meta"]["trogonai"]["usage"]["inputTokens"], 10);
}

#[test]
fn session_info_carries_the_title_and_when_it_changed() {
    let rendered = parsed(&session_info_update("hello", "2024-01-01T00:00:00Z"));

    assert_eq!(rendered["sessionUpdate"], "session_info_update");
    assert_eq!(rendered["title"], "hello");
    assert_eq!(rendered["updatedAt"], "2024-01-01T00:00:00Z");
}

#[test]
fn usage_update_reports_context_used_and_size() {
    assert_eq!(
        usage_update(8, 128_000),
        "{\"sessionUpdate\":\"usage_update\",\"used\":8,\"size\":128000}"
    );
}

#[test]
fn every_tool_call_tag_has_the_name_the_client_matches_on() {
    assert_eq!(tool_call_kind_wire_name(ToolCallKind::Read), "read");
    assert_eq!(tool_call_kind_wire_name(ToolCallKind::Edit), "edit");
    assert_eq!(tool_call_kind_wire_name(ToolCallKind::Delete), "delete");
    assert_eq!(tool_call_kind_wire_name(ToolCallKind::Move), "move");
    assert_eq!(tool_call_kind_wire_name(ToolCallKind::Search), "search");
    assert_eq!(tool_call_kind_wire_name(ToolCallKind::Execute), "execute");
    assert_eq!(tool_call_kind_wire_name(ToolCallKind::Think), "think");
    assert_eq!(tool_call_kind_wire_name(ToolCallKind::Fetch), "fetch");
    assert_eq!(tool_call_kind_wire_name(ToolCallKind::Other), "other");
    assert_eq!(tool_call_status_wire_name(ToolCallStatus::Pending), "pending");
    assert_eq!(tool_call_status_wire_name(ToolCallStatus::InProgress), "in_progress");
    assert_eq!(tool_call_status_wire_name(ToolCallStatus::Completed), "completed");
    assert_eq!(tool_call_status_wire_name(ToolCallStatus::Failed), "failed");
}

#[test]
fn an_update_is_wrapped_in_the_session_it_belongs_to() {
    let rendered = parsed(&session_update("sess_123", r#"{"sessionUpdate":"test"}"#));

    assert_eq!(rendered["sessionId"], "sess_123");
    assert_eq!(rendered["update"]["sessionUpdate"], "test");
}

#[test]
fn available_commands_ride_through_as_the_caller_rendered_them() {
    let rendered = parsed(&available_commands_update(r#"[{"name":"clear"}]"#));

    assert_eq!(rendered["sessionUpdate"], "available_commands_update");
    assert_eq!(rendered["availableCommands"][0]["name"], "clear");
}

#[test]
fn a_paused_route_reports_its_cause_attempt_and_line() {
    let status = RouteRecoveryStatus::requiring(
        RouteRecoveryKind::TerminalProviderError(PausedRecovery {
            attempt: Attempt::new(4, 10),
            cause: ModelRecoveryCause::SystemResumed,
            action: Some(ModelRecoveryAction::Paused),
            diagnostic: Some(ModelFailureDiagnostic::new("ConnectionResetByPeer")),
        }),
        ModelRecoveryRequiredAction::ContinueLater,
    );

    let rendered = parsed(&model_recovery_info_update(Some(&status), true));
    let recovery = &rendered["_meta"]["trogonai"]["modelResponseRecovery"];

    assert_eq!(recovery["state"], "paused");
    assert_eq!(recovery["kind"], "terminal_provider_error");
    assert_eq!(recovery["cause"], "system_resumed");
    assert_eq!(
        recovery["action"], "paused",
        "a paused recovery kind must carry its retry state"
    );
    assert_eq!(recovery["requiredAction"], "continue_later");
    assert_eq!(recovery["attempt"], 4);
    assert_eq!(recovery["attemptLimit"], 10);
    assert_eq!(recovery["durable"], true);
    assert!(
        recovery["message"]
            .as_str()
            .expect("the line is a string")
            .contains("ConnectionResetByPeer"),
        "what the provider said reaches the person reading the client"
    );
}

#[test]
fn a_recovered_route_says_so_and_carries_no_diagnostic() {
    let status = RouteRecoveryStatus::new(RouteRecoveryKind::AutoRecovered {
        attempt: Attempt::new(5, 10),
    });

    let rendered = parsed(&model_recovery_info_update(Some(&status), true));
    let recovery = &rendered["_meta"]["trogonai"]["modelResponseRecovery"];

    assert_eq!(recovery["state"], "recovered");
    assert_eq!(recovery["attempt"], 5);
    assert!(
        recovery.get("requiredAction").is_none(),
        "nothing is asked of the person once the turn came back"
    );
    assert!(recovery.get("cause").is_none());
}

#[test]
fn a_retry_under_way_reports_how_long_it_is_waiting() {
    let status = RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
        attempt: Attempt::new(2, 10),
        cause: ModelRecoveryCause::RateLimited,
        action: ModelRecoveryAction::RetryingRequest,
        delay: Duration::from_secs(30),
        deadline: None,
        diagnostic: None,
    }));

    let rendered = parsed(&model_recovery_info_update(Some(&status), false));
    let recovery = &rendered["_meta"]["trogonai"]["modelResponseRecovery"];

    assert_eq!(recovery["state"], "active");
    assert_eq!(recovery["kind"], "auto_retry");
    assert_eq!(recovery["cause"], "rate_limited");
    assert_eq!(recovery["action"], "retrying_request");
    assert_eq!(recovery["delaySeconds"], 30);
    assert_eq!(recovery["durable"], false);
}

#[test]
fn no_status_at_all_clears_what_the_client_was_showing() {
    let rendered = parsed(&model_recovery_info_update(None, false));

    assert_eq!(
        rendered["_meta"]["trogonai"]["modelResponseRecovery"],
        serde_json::Value::Null
    );
    assert_eq!(rendered["sessionUpdate"], "session_info_update");
}

#[test]
fn both_unsafe_states_keep_the_separate_names_the_wire_was_written_with() {
    for (reason, expected) in [
        (RouteRecoveryUnsafeReason::AssistantOutput, "unsafe_assistant_output"),
        (RouteRecoveryUnsafeReason::ToolStart, "unsafe_tool_start"),
    ] {
        let status = RouteRecoveryStatus::new(RouteRecoveryKind::Unsafe {
            reason,
            diagnostic: None,
        });

        let rendered = parsed(&model_recovery_info_update(Some(&status), false));

        assert_eq!(
            rendered["_meta"]["trogonai"]["modelResponseRecovery"]["kind"], expected,
            "the port folded these into one variant; the wire did not"
        );
    }
}
