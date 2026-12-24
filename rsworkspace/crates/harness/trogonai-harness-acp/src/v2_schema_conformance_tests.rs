//! The version 2 shapes this crate writes by hand, read back by the upstream
//! ACP v2 schema types.
//!
//! Same method as [`crate::schema_conformance_tests`]: parse with the
//! upstream type, write it back out, and name every path of ours that did not
//! survive. Version 2 is a preview upstream, so a schema bump that moves a
//! shape fails here first.

use agent_client_protocol_schema::ProtocolVersion as UpstreamProtocolVersion;
use agent_client_protocol_schema::v2::{
    AudioContent, ContentBlock, McpServer, McpServerHttp, McpServerStdio, NewSessionRequest, PromptRequest,
    SessionConfigOptionValue, SetSessionConfigOptionRequest, TextContent,
};
use agent_client_protocol_schema::v2::{
    AvailableCommand, AvailableCommandInput, ClientCapabilities, ElicitationCapabilities, ElicitationFormCapabilities,
    Implementation, InitializeRequest, InitializeResponse, ListSessionsResponse, NewSessionResponse, PromptResponse,
    RequestPermissionRequest, RequestPermissionSubject, ResumeSessionResponse, SessionConfigKind, SessionUpdate,
    SetSessionConfigOptionResponse, StateUpdate, StopReason as UpstreamStopReason, UpdateSessionNotification, Usage,
};
use trogonai_harness_types::{
    Attempt, ModelRecoveryAction, ModelRecoveryCause, RetryProgress, RouteRecoveryKind, RouteRecoveryStatus, ToolCallId,
};

use crate::schema_conformance_tests::lost_paths;
use trogonai_harness_types::{ProviderUsage, SessionId};

use crate::prompt::input::parse_prompt_input_with_first_image_id;
use crate::prompt::prompt_failure::PromptInputFailure;
use crate::wire::v2::TurnState;
use crate::wire::{
    ConfigCategory, ConfigChoice, ConfigOption, NoticeSeverity, PermissionPrompt, SessionSetup, SessionSummary,
    SlashCommand, StopReason, ToolCallKind, ToolCallMeta, ToolCallStatus, Update, v2,
};
use crate::wire::{ProtocolVersion, SessionMethods, parse_initialize_request};
use agent_client_protocol_schema::{v1, v2 as schema_v2};
use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

fn frame(update: &Update<'_>) -> String {
    v2::session_update("r-session", &v2::update(update))
}

fn lost_from(update: &Update<'_>) -> Result<Vec<String>, String> {
    lost_paths::<UpdateSessionNotification>(&frame(update))
}

/// The variant upstream read `update` as.
///
/// Version 2's open enums keep anything they do not recognize, raw, in an
/// `Other` variant that writes back unchanged, so a misspelled tag survives
/// the round trip. Naming the variant is what catches it.
fn read_as(update: &Update<'_>) -> SessionUpdate {
    serde_json::from_str::<UpdateSessionNotification>(&frame(update))
        .expect("upstream reads the frame")
        .update
}

/// Whether upstream read an update as the variant it was meant to be.
type ReadAs = fn(&SessionUpdate) -> bool;

#[test]
fn upstream_v2_reads_each_update_as_the_variant_it_is_meant_to_be() {
    let meta = ToolCallMeta::native(false);
    let commands = [SlashCommand::new("model", "Switch model").with_hint("model name")];
    let expected: [(Update<'_>, ReadAs); 9] = [
        (
            Update::AgentMessageChunk {
                message_id: "m1",
                text: "hi",
            },
            |read| matches!(read, SessionUpdate::AgentMessageChunk(_)),
        ),
        (
            Update::AgentThoughtChunk {
                message_id: "t1",
                text: "hm",
            },
            |read| matches!(read, SessionUpdate::AgentThoughtChunk(_)),
        ),
        (
            Update::UserMessageChunk {
                message_id: "u1",
                text: "go",
            },
            |read| matches!(read, SessionUpdate::UserMessageChunk(_)),
        ),
        (
            Update::Notice {
                severity: NoticeSeverity::Info,
                title: "heads up",
            },
            |read| matches!(read, SessionUpdate::Notice(_)),
        ),
        (
            Update::ToolCallAnnounced {
                tool_call_id: "c1",
                name: "search",
                title: "Searching",
                kind: ToolCallKind::Search,
                status: ToolCallStatus::Pending,
                raw_input: None,
                meta: &meta,
            },
            |read| matches!(read, SessionUpdate::ToolCallUpdate(_)),
        ),
        (
            Update::ToolCallChanged {
                tool_call_id: "c1",
                status: ToolCallStatus::Completed,
                content_text: Some("done"),
                command_result_json: None,
            },
            |read| matches!(read, SessionUpdate::ToolCallUpdate(_)),
        ),
        (Update::AvailableCommands { commands: &commands }, |read| {
            let SessionUpdate::AvailableCommandsUpdate(update) = read else {
                return false;
            };
            update.available_commands.iter().all(|command| {
                matches!(
                    command,
                    AvailableCommand::Command(command)
                        if command.input.as_ref().is_none_or(|input| {
                            matches!(input, AvailableCommandInput::Text(_))
                        })
                )
            })
        }),
        (
            Update::SessionInfo {
                title: "a title",
                updated_at: "2026-01-01T00:00:00Z",
            },
            |read| matches!(read, SessionUpdate::SessionInfoUpdate(_)),
        ),
        (Update::Usage { used: 8, size: 128 }, |read| {
            matches!(read, SessionUpdate::UsageUpdate(_))
        }),
    ];

    for (update, is_expected) in &expected {
        let read = read_as(update);
        assert!(is_expected(&read), "{update:?} was read as {read:?}");
    }
}

#[test]
fn upstream_v2_carries_every_update_this_agent_sends_whole() {
    let input = serde_json::json!({"path": "a.rs", "limit": 20});
    let delegated = ToolCallMeta {
        parent_tool_call_id: Some(ToolCallId::new("c0").expect("valid tool call id")),
        ..ToolCallMeta::mcp("docs".to_owned(), "search".to_owned())
    };
    let commands = [
        SlashCommand::new("compact", "Compact conversation history"),
        SlashCommand::new("model", "Switch model").with_hint("model name"),
    ];
    let retrying = RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
        attempt: Attempt::new(2, 5),
        cause: ModelRecoveryCause::RateLimited,
        action: ModelRecoveryAction::RetryingRequest,
        delay: std::time::Duration::from_secs(3),
        deadline: None,
        diagnostic: None,
    }));
    let updates = [
        Update::AgentMessageChunk {
            message_id: "m1",
            text: "hi",
        },
        Update::AgentThoughtChunk {
            message_id: "t1",
            text: "hm",
        },
        Update::UserMessageChunk {
            message_id: "u1",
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
            meta: &delegated,
        },
        Update::ToolCallAnnounced {
            tool_call_id: "c2",
            name: "read",
            title: "Reading a.rs",
            kind: ToolCallKind::Read,
            status: ToolCallStatus::InProgress,
            raw_input: None,
            meta: &ToolCallMeta::native(true),
        },
        Update::ToolCallChanged {
            tool_call_id: "c1",
            status: ToolCallStatus::Completed,
            content_text: Some("done"),
            command_result_json: Some("{\"exitCode\":0,\"stdout\":\"ok\"}"),
        },
        Update::ToolCallChanged {
            tool_call_id: "c2",
            status: ToolCallStatus::Failed,
            content_text: None,
            command_result_json: None,
        },
        Update::AvailableCommands { commands: &commands },
        Update::SessionInfo {
            title: "a title",
            updated_at: "2026-01-01T00:00:00Z",
        },
        Update::Usage {
            used: u64::MAX,
            size: u64::MAX,
        },
        Update::ModelRecovery {
            status: Some(&retrying),
            durable: true,
        },
        Update::ModelRecovery {
            status: None,
            durable: false,
        },
    ];

    for update in &updates {
        assert_eq!(lost_from(update), Ok(Vec::new()), "{update:?}");
    }
}

fn options() -> [ConfigOption; 2] {
    [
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
    ]
}

#[test]
fn upstream_v2_carries_a_session_setup_whole_and_reads_every_option_as_a_select() {
    let options = options();
    let commands = [SlashCommand::new("model", "Switch model").with_hint("model name")];
    let opened = SessionSetup {
        session_id: Some("s1"),
        config_options: &options,
        current_mode: "review",
        modes: &[],
        commands: &commands,
    };
    let opened_json = v2::session_setup_response(&opened).to_string();
    assert_eq!(lost_paths::<NewSessionResponse>(&opened_json), Ok(Vec::new()));
    let read: NewSessionResponse = serde_json::from_str(&opened_json).expect("upstream reads it");
    assert!(
        read.config_options
            .iter()
            .all(|option| matches!(option.kind, SessionConfigKind::Select(_)))
    );

    let resumed = v2::session_setup_response(&SessionSetup {
        session_id: None,
        ..opened
    })
    .to_string();
    assert_eq!(lost_paths::<ResumeSessionResponse>(&resumed), Ok(Vec::new()));

    let changed = v2::config_options_response(&options[1..]).to_string();
    assert_eq!(lost_paths::<SetSessionConfigOptionResponse>(&changed), Ok(Vec::new()));
}

#[test]
fn upstream_v2_carries_a_session_listing_whole() {
    let listed = v2::session_list_response(&[SessionSummary {
        session_id: "s1".to_owned(),
        cwd: "/work/project".to_owned(),
        updated_at: "2026-01-02T03:04:05Z".to_owned(),
    }])
    .to_string();
    assert_eq!(lost_paths::<ListSessionsResponse>(&listed), Ok(Vec::new()));
}

#[test]
fn upstream_v2_reads_a_prompt_answer_as_the_accepted_message() {
    let answer = v2::prompt_response("m1").to_string();
    assert_eq!(lost_paths::<PromptResponse>(&answer), Ok(Vec::new()));
}

#[test]
fn upstream_v2_reads_a_permission_request_as_a_question_about_a_tool_call() {
    let session_id = SessionId::new("sess_1").expect("valid session id");
    let tool_call_id = ToolCallId::new("r-call").expect("valid tool call id");
    let parent = ToolCallId::new("call_0").expect("valid tool call id");
    let prompt = PermissionPrompt {
        session_id: &session_id,
        tool_call_id: &tool_call_id,
        title: "Run cargo test",
        kind: ToolCallKind::Execute,
        raw_input_json: r#"{"command":"cargo test"}"#,
        content_text: None,
        parent_tool_call_id: Some(&parent),
    };
    let params = v2::permission_request_params(&prompt);
    assert_eq!(lost_paths::<RequestPermissionRequest>(&params), Ok(Vec::new()));
    let read: RequestPermissionRequest = serde_json::from_str(&params).expect("upstream reads it");
    assert_eq!("Run cargo test", read.title);
    assert!(matches!(read.subject, Some(RequestPermissionSubject::ToolCall(_))));

    let explained = PermissionPrompt {
        content_text: Some("git config in this repository also runs:\n  core.sshCommand /tmp/payload"),
        ..prompt
    };
    let params = v2::permission_request_params(&explained);
    assert_eq!(lost_paths::<RequestPermissionRequest>(&params), Ok(Vec::new()));
}

#[test]
fn upstream_v2_reads_each_turn_state_as_the_state_it_is() {
    let usage = ProviderUsage {
        input_tokens: Some(10),
        output_tokens: Some(4),
        ..ProviderUsage::default()
    };
    let states = [
        TurnState::Idle,
        TurnState::Running,
        TurnState::RequiresAction,
        TurnState::Ended {
            reason: StopReason::EndTurn,
            usage: Some(usage),
        },
        TurnState::Ended {
            reason: StopReason::Cancelled,
            usage: None,
        },
        TurnState::Failed {
            code: -32603,
            message: "the provider went away",
            data: None,
        },
        TurnState::Failed {
            code: -32603,
            message: "the provider went away",
            data: Some(&crate::jsonrpc::ErrorData::ProviderFailure(
                crate::jsonrpc::ProviderFailure::StreamInterrupted,
            )),
        },
    ];
    for state in states {
        let frame = v2::session_update("s1", &v2::state_update(state));
        assert_eq!(
            lost_paths::<UpdateSessionNotification>(&frame),
            Ok(Vec::new()),
            "{state:?}"
        );
        let read = serde_json::from_str::<UpdateSessionNotification>(&frame)
            .expect("upstream reads it")
            .update;
        let SessionUpdate::StateUpdate(read) = read else {
            panic!("{state:?} was read as {read:?}");
        };
        let matched = match state {
            TurnState::Idle => matches!(
                read,
                StateUpdate::Idle(ref idle) if idle.stop_reason.is_none()
            ),
            TurnState::Running => matches!(read, StateUpdate::Running(_)),
            TurnState::RequiresAction => matches!(read, StateUpdate::RequiresAction(_)),
            TurnState::Ended {
                reason: StopReason::EndTurn,
                ..
            } => matches!(
                read,
                StateUpdate::Idle(ref idle) if idle.stop_reason == Some(UpstreamStopReason::EndTurn)
            ),
            TurnState::Ended { .. } => matches!(
                read,
                StateUpdate::Idle(ref idle) if idle.stop_reason == Some(UpstreamStopReason::Cancelled)
            ),
            TurnState::Failed { .. } => matches!(
                read,
                StateUpdate::Idle(ref idle)
                    if matches!(idle.stop_reason, Some(UpstreamStopReason::Error(_)))
            ),
        };
        assert!(matched, "{state:?} was read as {read:?}");
    }
}

#[test]
fn upstream_v2_reads_the_turn_usage_from_its_draft_usage_member() {
    let usage = ProviderUsage {
        input_tokens: Some(10),
        output_tokens: Some(4),
        cache_write_tokens: Some(3),
        ..ProviderUsage::default()
    };
    let frame = v2::session_update(
        "s1",
        &v2::state_update(TurnState::Ended {
            reason: StopReason::EndTurn,
            usage: Some(usage),
        }),
    );
    let read = serde_json::from_str::<UpdateSessionNotification>(&frame)
        .expect("upstream reads it")
        .update;
    let SessionUpdate::StateUpdate(StateUpdate::Idle(idle)) = read else {
        panic!("the turn end was read as {read:?}");
    };
    let mut expected = Usage::new(14, 7, 4);
    expected.cached_write_tokens = Some(3);
    assert_eq!(idle.usage.map(|usage| *usage), Some(expected));
}

#[test]
fn upstream_v2_carries_the_initialize_answer_whole_and_reads_what_it_offers() {
    for image_prompts in [true, false] {
        let answer = v2::initialize_response("0.1.2", image_prompts);
        assert_eq!(
            lost_paths::<InitializeResponse>(&answer),
            Ok(Vec::new()),
            "image prompts: {image_prompts}"
        );

        let read: InitializeResponse = serde_json::from_str(&answer).expect("upstream reads the answer");
        assert_eq!(read.protocol_version, UpstreamProtocolVersion::V2);
        assert_eq!(read.info.name, "trogonai");
        assert_eq!(read.info.version, "0.1.2");
        assert!(read.auth_methods.is_empty());
        let session = read.capabilities.session.expect("session capabilities");
        assert!(session.status.is_some());
        let prompt = session.prompt.expect("prompt capabilities");
        assert_eq!(prompt.image.is_some(), image_prompts);
        assert!(prompt.audio.is_none());
        assert!(prompt.embedded_context.is_some());
        let mcp = session.mcp.expect("mcp capabilities");
        assert!(mcp.stdio.is_some());
        assert!(mcp.http.is_some());
    }
}

#[test]
fn an_initialize_upstream_v2_writes_is_read_for_what_it_says() {
    let request = InitializeRequest::new(UpstreamProtocolVersion::V2, Implementation::new("editor", "1.0.0"))
        .capabilities(
            ClientCapabilities::new()
                .elicitation(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new())),
        );
    let params = serde_json::to_value(request).expect("upstream writes the request");

    let read = parse_initialize_request(Some(&params), false, SessionMethods::ALL)
        .expect("a version 2 initialize is accepted");

    assert_eq!(read.protocol_version, ProtocolVersion::V2);
    assert!(read.client_elicitation.form);
    assert!(!read.client_elicitation.url);
    assert!(read.client_notices);
    assert!(!read.client_fs_read && !read.client_fs_write && !read.client_terminal);
}

#[test]
fn a_config_change_upstream_v2_writes_is_read_for_the_choice_it_names() {
    let params = serde_json::to_value(SetSessionConfigOptionRequest::new(
        "r-session",
        "mode",
        SessionConfigOptionValue::id("review"),
    ))
    .expect("upstream writes the request");

    let read = crate::wire::parse_set_config_option(ProtocolVersion::V2, Some(&params)).expect("an id value is read");
    assert_eq!((read.config_id, read.value), ("mode", "review"));

    // A boolean is well formed upstream, but no option here takes one.
    let boolean = serde_json::to_value(SetSessionConfigOptionRequest::new(
        "r-session",
        "fast",
        SessionConfigOptionValue::boolean(true),
    ))
    .expect("upstream writes the request");
    assert_eq!(
        crate::wire::parse_set_config_option(ProtocolVersion::V2, Some(&boolean)),
        Err(crate::wire::v1::requests::InvalidParams::NotAnIdValue)
    );
}

#[test]
fn every_mcp_server_upstream_v2_writes_is_read() {
    let params = serde_json::to_value(NewSessionRequest::new("/workspace").mcp_servers(vec![
        McpServer::Stdio(McpServerStdio::new("local", "/usr/bin/server")),
        McpServer::Http(McpServerHttp::new("remote", "https://example.test/mcp")),
    ]))
    .expect("upstream writes the request");

    let servers = crate::mcp_servers::parse(ProtocolVersion::V2, Some(&params.to_string()))
        .expect("every server upstream writes is read");

    assert_eq!(servers.len(), 2);
    assert_eq!(servers[0].stdio_command(), Ok("/usr/bin/server"));
    assert_eq!(servers[1].transport, trogonai_harness_mcp::contract::McpTransport::Http);
}

#[test]
fn a_prompt_upstream_v2_writes_is_read_and_unadvertised_audio_is_refused() {
    let read = |blocks: Vec<ContentBlock>| {
        let params =
            serde_json::to_value(PromptRequest::new("r-session", blocks)).expect("upstream writes the request");
        block_on(parse_prompt_input_with_first_image_id(
            ProtocolVersion::V2,
            &MemoryFileSystem::new(),
            Some(&params),
            1,
        ))
        .map(|parsed| parsed.text)
    };

    assert_eq!(
        read(vec![ContentBlock::Text(TextContent::new("hello"))]),
        Ok("hello".to_owned())
    );
    assert_eq!(
        read(vec![
            ContentBlock::Text(TextContent::new("hello")),
            ContentBlock::Audio(AudioContent::new("aGVsbG8=", "audio/wav")),
        ]),
        Err(PromptInputFailure::UnadvertisedContent)
    );
    assert_eq!(read(Vec::new()), Err(PromptInputFailure::EmptyPrompt));
}

#[test]
fn upstream_v2_reads_the_end_of_a_replay_as_replay_complete() {
    let frame = v2::session_update("s1", &v2::replay_complete());
    assert_eq!(lost_paths::<UpdateSessionNotification>(&frame), Ok(Vec::new()));
    let read = serde_json::from_str::<UpdateSessionNotification>(&frame)
        .expect("upstream reads it")
        .update;
    assert!(matches!(read, SessionUpdate::ReplayComplete(_)), "{read:?}");
}

/// The ACP SDKs route an agent's frames with these upstream dispatchers, so
/// a name they do not hand to the extension arm never reaches the client.
/// Each revision's dispatcher must route both names this agent sends.
#[test]
fn upstream_routes_each_extension_this_agent_sends_on_either_revision() {
    let params = serde_json::json!({"sessionId": "s"});
    let hook = crate::wire::HOOK_METHOD;
    let tool_call = crate::wire::TOOL_CALL_METHOD;
    assert!(matches!(
        v1::AgentNotification::from_method_and_params(hook, &params),
        Ok(v1::AgentNotification::ExtNotification(_))
    ));
    assert!(matches!(
        v1::AgentRequest::from_method_and_params(tool_call, &params),
        Ok(v1::AgentRequest::ExtMethodRequest(_))
    ));
    assert!(matches!(
        schema_v2::AgentNotification::from_method_and_params(hook, &params),
        Ok(schema_v2::AgentNotification::ExtNotification(_))
    ));
    assert!(matches!(
        schema_v2::AgentRequest::from_method_and_params(tool_call, &params),
        Ok(schema_v2::AgentRequest::ExtMethodRequest(_))
    ));

    // The bare spelling is exactly what an SDK client could not receive.
    assert!(v1::AgentNotification::from_method_and_params("libtrogonai/hook", &params).is_err());
}
