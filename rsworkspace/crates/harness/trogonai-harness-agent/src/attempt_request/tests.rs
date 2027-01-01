use crate::context_contract::{ContextProvider, Interactivity, TransientContextInput};
use crate::project_context::DefaultContextProvider;
use crate::runtime_context::{RuntimeContextPolicy, STALE_SHELL_HANDLES_CONTEXT};
use futures_executor::block_on;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use trogonai_harness_contracts::provider::{ResponsesCacheKey, ToolChoice, ToolDescriptions};
use trogonai_harness_contracts::{PermissionMode, ToolRisk};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host_builder};
use trogonai_harness_host::{CancelToken, MapEnvironment, TraceContext, Tracer};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_types::context_note::{CapturedRuntimeContext, ContextNote, ContextNoteKind};
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::lifecycle_id::{StepId, ToolPresentationGroupId};
use trogonai_harness_types::{ModelId, ProviderReplay, ToolName, TurnId};
use trogonai_harness_workspace::{AccessScope, ChangeTracker, FileChange, Preimage, WorkspaceRoot};

use super::*;
use crate::loop_state::{LastWord, StepRequestInput, TurnLoopStart};
use crate::prompt_context::StepOverlay;
use crate::prompt_queue::{PermissionSnapshot, PromptRoute};
use crate::repeated_reads::DuplicateReadPolicy;
use crate::request_image_budget::RequestByteLimit;
use crate::runtime_config::{GatewayTarget, SystemPreamble};
use crate::tool_contracts::{SelectedDynamicTool, ToolExecutionResult};
use crate::tool_schema_advertisement::{SchemaKeyOrder, ToolSchemaOrder};
use crate::turn_execution::advertised_dynamic_tool_names;
use trogonai_harness_tooling::command_contract::CommandStatus;
use trogonai_harness_tooling::managed_execution::{Snapshot, SnapshotState};
use trogonai_harness_tooling::managed_execution_contract::{Backend, Persistence};

#[test]
fn unavailable_tool_images_become_a_bounded_provider_notice() {
    let mut messages = vec![Message::ToolResult {
        tool_call_id: trogonai_harness_types::ToolCallId::new("call-image").expect("call id"),
        tool_name: ToolName::new("screenshot").expect("tool name"),
        content: "captured image".to_owned(),
        status: trogonai_harness_types::ToolStatus::Success,
        memory: Some(
            ToolResultMemory::inline(14, 14, false)
                .saving_images("image-1")
                .marking_images_unavailable(),
        ),
        created_at: None,
    }];

    project_unavailable_tool_images(&mut messages, 48);

    let Message::ToolResult {
        content,
        memory: Some(memory),
        ..
    } = &messages[0]
    else {
        panic!("tool result");
    };
    assert!(content.starts_with("[Saved tool images are unavailable"));
    assert!(content.len() <= 48);
    assert!(memory.images_unavailable());
    assert!(!memory.has_images());
}

#[test]
fn a_missing_image_artifact_names_itself_in_the_provider_notice() {
    let mut messages = vec![unavailable_image(Some(
        trogonai_harness_types::memory::ImageUnavailableCause::Missing,
    ))];
    project_unavailable_tool_images(&mut messages, 256);
    let Message::ToolResult { content, .. } = &messages[0] else {
        panic!("tool result");
    };
    assert!(content.starts_with("[Saved tool images are missing"));
}

#[test]
fn a_corrupt_image_artifact_names_itself_in_the_provider_notice() {
    let mut messages = vec![unavailable_image(Some(
        trogonai_harness_types::memory::ImageUnavailableCause::Corrupt,
    ))];
    project_unavailable_tool_images(&mut messages, 256);
    let Message::ToolResult { content, .. } = &messages[0] else {
        panic!("tool result");
    };
    assert!(content.starts_with("[Saved tool images are corrupt"));
}

#[test]
fn a_corrupt_saved_image_reaches_the_gateway_as_a_notice_and_no_image_message() {
    let mut messages = vec![unavailable_image(Some(
        trogonai_harness_types::memory::ImageUnavailableCause::Corrupt,
    ))];
    project_unavailable_tool_images(&mut messages, 256);
    let request = trogonai_harness_contracts::ProviderRequest {
        model: a_model(),
        messages,
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: trogonai_harness_contracts::RequestOptions::default(),
        images: trogonai_harness_contracts::VerifiedImages::none(),
    };

    let body: serde_json::Value =
        serde_json::from_str(&trogonai_harness_gateway::request_body(&request).expect("a body")).expect("json");

    let prompt = body["prompt"].as_array().expect("a prompt");
    assert_eq!(prompt.len(), 1);
    let output = &prompt[0]["content"][0]["output"];
    assert_eq!(output["type"], "text");
    assert!(
        output["value"]
            .as_str()
            .expect("text")
            .starts_with("[Saved tool images are corrupt")
    );
}

fn unavailable_image(cause: Option<trogonai_harness_types::memory::ImageUnavailableCause>) -> Message {
    Message::ToolResult {
        tool_call_id: trogonai_harness_types::ToolCallId::new("call-image").expect("call id"),
        tool_name: ToolName::new("screenshot").expect("tool name"),
        content: "captured image".to_owned(),
        status: trogonai_harness_types::ToolStatus::Success,
        memory: Some(
            ToolResultMemory::inline(14, 14, false)
                .saving_images("image-1")
                .marking_images_unavailable_because(cause),
        ),
        created_at: None,
    }
}

fn a_model() -> ModelId {
    ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id")
}

fn a_job() -> QueuedPrompt {
    QueuedPrompt::new(
        "rename the file",
        PromptRoute {
            model: a_model(),
            authorization: Credential::new("secret").expect("a well-formed credential").into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        },
    )
}

fn a_config() -> RuntimeConfig {
    RuntimeConfig::new(
        GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        CancelToken::new(),
    )
}

fn a_state(config: &RuntimeConfig, job: &QueuedPrompt) -> TurnLoopState {
    TurnLoopState::begin(TurnLoopStart {
        config,
        job,
        context_enabled: false,
        turn_context: TraceContext::new(),
        stable_prefix: &[],
        history_messages: &[],
        project_notes: None,
    })
    .expect("a prompt that can be run")
}

fn an_opening(last_word: Option<LastWord>) -> StepOpening {
    StepOpening {
        context: TraceContext::new(),
        presentation_group: ToolPresentationGroupId::new(TurnId::new(1), StepId::new(1)),
        last_word,
    }
}

fn a_request(
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    state: &TurnLoopState,
    opening: StepOpening,
) -> AttemptRequest {
    a_request_offering(config, job, state, opening, Vec::new())
}

fn a_request_offering(
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    state: &TurnLoopState,
    opening: StepOpening,
    offered_tools: Vec<ToolSpec>,
) -> AttemptRequest {
    AttemptRequest::prepare(AttemptRequestInput {
        config,
        job,
        state,
        capabilities: &Capabilities::for_model(job.route.model.as_str()),
        opening,
        messages: GatewayRequestMessages::build(
            &[Message::system("be careful")],
            &[],
            &[],
            Message::user(&job.prompt),
            &[],
        ),
        checkpoint_assistant_source: "half an answer",
        vision_tool_registered: false,
        offered_tools,
        registry: &trogonai_harness_tooling::Registry::new(),
    })
    .expect("a request that can be laid out")
}

#[test]
fn a_prompt_image_goes_out_on_the_prompt_wherever_the_layout_puts_it() {
    let attachment = trogonai_harness_types::ImageAttachment {
        id: 1,
        path: "/tmp/shot.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("/tmp/snapshots/image-1.bin".to_owned()),
        snapshot_sha256: None,
    };
    let mut job = a_job();
    job.images = vec![attachment.clone()];
    job.authorized_image_catalog =
        trogonai_harness_images::ImageCatalog::collect(&[], std::slice::from_ref(&attachment)).expect("a catalog");
    let config = a_config();
    let state = a_state(&config, &job);
    let vision = ToolName::new("vision").expect("a tool name");
    let call_id = trogonai_harness_types::ToolCallId::new("call-vision").expect("a call id");
    let native = Capabilities::resolve(
        job.route.model.as_str(),
        Some(&trogonai_harness_gateway::GatewayMetadata {
            features: trogonai_harness_gateway::capabilities::ModelFeatures {
                vision: true,
                file_input: true,
                ..Default::default()
            },
            ..Default::default()
        }),
    );
    let request = AttemptRequest::prepare(AttemptRequestInput {
        config: &config,
        job: &job,
        state: &state,
        capabilities: &native,
        opening: an_opening(None),
        messages: GatewayRequestMessages::build(
            &[Message::system("be careful")],
            &[],
            &[
                Message::user("what was in the old one"),
                Message::assistant(
                    None,
                    vec![trogonai_harness_types::ToolCall::local(
                        call_id.clone(),
                        vision.clone(),
                        r#"{"image_ids":[1]}"#.to_owned(),
                    )],
                ),
                Message::tool_result(call_id, vision, "a cat", trogonai_harness_types::ToolStatus::Success),
            ],
            Message::User {
                content: job.prompt.clone(),
                images: job.images.clone(),
            },
            &[],
        ),
        checkpoint_assistant_source: "",
        vision_tool_registered: false,
        offered_tools: vec![a_read_file_tool()],
        registry: &trogonai_harness_tooling::Registry::new(),
    })
    .expect("a request that can be laid out");
    let png = b"\x89PNG\r\n\x1a\nbody".to_vec();
    let mut held = VerifiedAttachments::none();
    held.hold(
        attachment,
        trogonai_harness_images::VerifiedSnapshot::from_admitted(png, "image/png"),
    );

    let sent = request.sent_as(a_model(), &held);

    let user_index = sent
        .messages
        .iter()
        .rposition(|message| matches!(message, Message::User { .. }))
        .expect("the prompt");
    assert_eq!(sent.images.message_indexes().collect::<Vec<_>>(), vec![user_index]);
    let body: serde_json::Value =
        serde_json::from_str(&trogonai_harness_gateway::request_body(&sent).expect("a body the gateway accepts"))
            .expect("json");
    let prompt = body["prompt"].as_array().expect("a prompt");
    let parts = prompt
        .iter()
        .rev()
        .find(|entry| entry["role"] == "user")
        .and_then(|entry| entry["content"].as_array())
        .expect("the prompt's parts");
    assert_eq!(parts.len(), 2);
    assert_eq!(
        parts[0]["text"],
        format!(
            "[Image #1 (image/png) is saved at \"/tmp/snapshots/image-1.bin\".]\n{}",
            job.prompt
        )
    );
    assert_eq!(parts[1]["type"], "file");
}

fn a_read_file_tool() -> ToolSpec {
    ToolSpec {
        name: ToolName::new("read_file").expect("a tool name"),
        description: "reads a file".to_owned(),
        input_schema: serde_json::json!({"type": "object"}),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::tool::PermissionTarget::default(),
        permission_category: None,
    }
}

fn saved_image(id: usize, source: &str, snapshot: Option<&str>) -> trogonai_harness_types::ImageAttachment {
    trogonai_harness_types::ImageAttachment {
        id,
        path: source.to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: snapshot.map(str::to_owned),
        snapshot_sha256: None,
    }
}

/// The text of the user turn a request carrying `attachments` sends, and
/// the messages a recovery would be rebuilt from.
fn prompt_text_sent(
    attachments: &[trogonai_harness_types::ImageAttachment],
    offered_tools: Vec<ToolSpec>,
) -> (String, Vec<Message>) {
    let mut job = a_job();
    job.images = attachments.to_vec();
    job.authorized_image_catalog = trogonai_harness_images::ImageCatalog::collect(&[], attachments).expect("a catalog");
    let config = a_config();
    let state = a_state(&config, &job);
    let native = Capabilities::resolve(
        job.route.model.as_str(),
        Some(&trogonai_harness_gateway::GatewayMetadata {
            features: trogonai_harness_gateway::capabilities::ModelFeatures {
                vision: true,
                file_input: true,
                ..Default::default()
            },
            ..Default::default()
        }),
    );
    let request = AttemptRequest::prepare(AttemptRequestInput {
        config: &config,
        job: &job,
        state: &state,
        capabilities: &native,
        opening: an_opening(None),
        messages: GatewayRequestMessages::build(
            &[Message::system("be careful")],
            &[],
            &[],
            Message::User {
                content: job.prompt.clone(),
                images: job.images.clone(),
            },
            &[],
        ),
        checkpoint_assistant_source: "",
        vision_tool_registered: false,
        offered_tools,
        registry: &trogonai_harness_tooling::Registry::new(),
    })
    .expect("a request that can be laid out");
    let mut held = VerifiedAttachments::none();
    for attachment in attachments {
        held.hold(
            attachment.clone(),
            trogonai_harness_images::VerifiedSnapshot::from_admitted(b"\x89PNG\r\n\x1a\nbody".to_vec(), "image/png"),
        );
    }
    let sent = request.sent_as(a_model(), &held);
    let body: serde_json::Value =
        serde_json::from_str(&trogonai_harness_gateway::request_body(&sent).expect("a body the gateway accepts"))
            .expect("json");
    let text = body["prompt"]
        .as_array()
        .and_then(|prompt| prompt.iter().rev().find(|entry| entry["role"] == "user"))
        .and_then(|entry| entry["content"][0]["text"].as_str())
        .expect("the prompt's text")
        .to_owned();
    (text, request.settled_by(a_model(), None).recovery_source_messages)
}

#[test]
fn a_request_names_the_saved_copy_of_each_attached_image_and_never_its_source() {
    let attachments = vec![
        saved_image(
            1,
            "/Homes/me/Desktop/Screen Shot.png",
            Some("/home/me/.trogonai-agent/sessions/s1/images/a \"b\" [c].bin"),
        ),
        saved_image(2, "/Homes/me/Desktop/other.png", None),
        saved_image(3, "/Homes/me/Desktop/third.png", Some("/home/me/s1/line\nbreak.bin")),
    ];

    let (text, recovery_source) = prompt_text_sent(&attachments, vec![a_read_file_tool()]);

    let note = |id: usize, path: &str| {
        format!(
            "[Image #{id} (image/png) is saved at {}.]\n",
            serde_json::to_string(path).expect("a json string")
        )
    };
    assert_eq!(
        text,
        format!(
            "{}{}rename the file",
            note(1, "/home/me/.trogonai-agent/sessions/s1/images/a \"b\" [c].bin"),
            note(3, "/home/me/s1/line\nbreak.bin"),
        )
    );
    assert!(!text.contains("Desktop"));
    assert_eq!(
        recovery_source,
        vec![
            Message::system("be careful"),
            Message::User {
                content: "rename the file".to_owned(),
                images: attachments,
            },
        ]
    );
}

#[test]
fn a_text_only_model_shown_an_image_is_offered_the_vision_tool_it_must_call() {
    // Offered the way `ask` and ACP offer tools: through the real registry's
    // projection, where `vision` is registered but not advertised.
    let registry = trogonai_harness_tooling::Registry::new()
        .with(std::sync::Arc::new(crate::vision::VisionTool::new()))
        .expect("vision registers");
    let offered_tools = registry
        .advertise(
            &trogonai_harness_host::memory::memory_host(trogonai_harness_host::memory::MemoryFileSystem::new()),
            &trogonai_harness_contracts::AllowAll,
            trogonai_harness_contracts::PermissionMode::Auto,
        )
        .offered_specs()
        .to_vec();

    let attachments = [saved_image(1, "/src/a.png", None)];
    let mut job = a_job();
    job.images = attachments.to_vec();
    job.authorized_image_catalog =
        trogonai_harness_images::ImageCatalog::collect(&[], &attachments).expect("a catalog");
    let config = a_config();
    let state = a_state(&config, &job);
    let text_only = Capabilities::resolve(
        job.route.model.as_str(),
        Some(&trogonai_harness_gateway::GatewayMetadata::default()),
    );
    let request = AttemptRequest::prepare(AttemptRequestInput {
        config: &config,
        job: &job,
        state: &state,
        capabilities: &text_only,
        opening: an_opening(None),
        messages: GatewayRequestMessages::build(
            &[Message::system("be careful")],
            &[],
            &[],
            Message::User {
                content: job.prompt.clone(),
                images: job.images.clone(),
            },
            &[],
        ),
        checkpoint_assistant_source: "",
        vision_tool_registered: true,
        offered_tools,
        registry: &trogonai_harness_tooling::Registry::new(),
    })
    .expect("a request that can be laid out");

    assert_eq!(request.mode(), VisionMode::Required);
    assert!(
        request
            .exposure()
            .tools()
            .iter()
            .any(|spec| spec.name.as_str() == "vision"),
        "a step that requires a vision call must be able to declare it"
    );
}

#[test]
fn a_request_that_cannot_read_files_does_not_name_where_an_image_is_saved() {
    let attachments = [saved_image(1, "/src/a.png", Some("/home/me/s1/a.bin"))];

    let (text, _) = prompt_text_sent(&attachments, Vec::new());

    assert_eq!(text, "rename the file");
}

#[test]
fn a_guest_artifact_reference_is_not_named_as_where_an_image_is_saved() {
    let attachments = [saved_image(
        1,
        "/src/a.png",
        Some("trogonai-artifact:scope\tid\tbinary\timage/png\t4\tab\t-"),
    )];

    let (text, _) = prompt_text_sent(&attachments, vec![a_read_file_tool()]);

    assert_eq!(text, "rename the file");
}

#[test]
fn a_fresh_attempt_carries_the_conversation_exactly_as_written() {
    let config = a_config();
    let job = a_job();
    let state = a_state(&config, &job);
    let request = a_request(&config, &job, &state, an_opening(None));
    assert_eq!(request.messages().len(), 2);
    assert_eq!(request.route(), VisionRoute::NativeImages);
    assert_eq!(request.mode(), VisionMode::Unavailable);
    assert_eq!(request.exposure().choice(), &ToolChoice::Auto);
}

#[test]
fn hosted_tool_descriptions_reach_the_configured_provider_only_by_opt_in() {
    let mut job = a_job();
    job.provider = trogonai_harness_types::ProviderId::parse("local").expect("configured provider");
    let mut config = a_config();
    let sent_policy = |config: &RuntimeConfig| {
        let state = a_state(config, &job);
        let request = a_request(config, &job, &state, an_opening(None));
        let sent = request.sent_as(a_model(), &trogonai_harness_contracts::VerifiedAttachments::none());
        sent.options.provider.tool_descriptions
    };
    assert_eq!(sent_policy(&config), ToolDescriptions::Capped);
    config.tool_descriptions = ToolDescriptions::Complete;
    assert_eq!(sent_policy(&config), ToolDescriptions::Complete);
}

#[test]
fn gateway_provider_routing_rides_on_gateway_turns_and_nowhere_else() {
    let routing = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["bedrock"]).expect("a valid order"),
        true,
    );
    let mut config = a_config();
    config.settings.routing = routing.clone();
    let mut job = a_job();
    let state = a_state(&config, &job);
    let request = a_request(&config, &job, &state, an_opening(None));
    assert_eq!(request.provider_options().routing, routing);

    job.provider = trogonai_harness_types::ProviderId::Codex;
    let request = a_request(&config, &job, &state, an_opening(None));
    assert!(request.provider_options().routing.is_gateway_default());
}

#[test]
fn a_resumed_attempt_opens_with_what_happened_to_the_one_before_it() {
    let config = a_config();
    let job = a_job();
    let mut state = a_state(&config, &job);
    state.recovery.strategy = Some(Strategy::ContinueResponse);
    let request = a_request(&config, &job, &state, an_opening(None));
    assert_eq!(request.messages().len(), 2);
    assert!(matches!(request.messages()[0], Message::System { .. }));
    assert_eq!(request.messages()[0].content(), Some("be careful"));
    assert!(matches!(request.messages()[1], Message::User { .. }));
    let instruction = request.messages()[1]
        .content()
        .expect("an instruction with something in it");
    assert!(instruction.contains("half an answer"));
    assert!(instruction.contains(&job.prompt));
}

#[test]
fn a_last_word_asks_for_no_call_and_keeps_the_tool_list() {
    let config = a_config();
    let job = a_job();
    let state = a_state(&config, &job);
    let ordinary = a_request_offering(&config, &job, &state, an_opening(None), vec![a_read_file_tool()]);
    for last_word in [
        LastWord::PermissionRecovery,
        LastWord::StepLimitWrapUp,
        LastWord::ReportDue,
    ] {
        let request = a_request_offering(
            &config,
            &job,
            &state,
            an_opening(Some(last_word)),
            vec![a_read_file_tool()],
        );
        assert_eq!(request.exposure().tools().len(), 1, "{last_word:?}");
        assert_eq!(request.exposure().tools(), ordinary.exposure().tools(), "{last_word:?}");
        assert_eq!(
            request.exposure().dynamic(),
            ordinary.exposure().dynamic(),
            "{last_word:?}"
        );
        assert_eq!(request.exposure().choice(), &ToolChoice::None, "{last_word:?}");
        assert_eq!(request.mode(), VisionMode::Unavailable, "{last_word:?}");
    }
}

#[test]
fn a_full_window_catalog_limit_reaches_the_gateway_as_a_bounded_cap() {
    let config = a_config();
    let job = a_job();
    let state = a_state(&config, &job);
    let capabilities = Capabilities::resolve(
        job.route.model.as_str(),
        Some(&trogonai_harness_gateway::GatewayMetadata {
            reasoning: trogonai_harness_gateway::Reasoning::default(),
            features: trogonai_harness_gateway::ModelFeatures::default(),
            context_window: NonZeroU32::new(1_048_576),
            max_output_tokens: NonZeroU32::new(1_048_576),
        }),
    );
    let request = AttemptRequest::prepare(AttemptRequestInput {
        config: &config,
        job: &job,
        state: &state,
        capabilities: &capabilities,
        opening: an_opening(None),
        messages: GatewayRequestMessages::build(
            &[Message::system("be careful")],
            &[],
            &[],
            Message::user(&job.prompt),
            &[],
        ),
        checkpoint_assistant_source: "",
        vision_tool_registered: false,
        offered_tools: Vec::new(),
        registry: &trogonai_harness_tooling::Registry::new(),
    })
    .expect("a request that can be laid out");

    let sent = request.sent_as(a_model(), &trogonai_harness_contracts::VerifiedAttachments::none());
    let body: serde_json::Value =
        serde_json::from_str(&trogonai_harness_gateway::request_body(&sent).expect("a body")).expect("json");

    assert_eq!(body["maxOutputTokens"], 32_768);
    assert_eq!(
        crate::prompt_context::usable_input_tokens(&capabilities),
        Some(1_048_576 - 32_768)
    );
}

#[test]
fn an_answered_request_hands_the_step_what_it_sent() {
    let config = a_config();
    let job = a_job();
    let mut state = a_state(&config, &job);
    state.recovery.strategy = Some(Strategy::RetryRequest);
    let request = a_request(&config, &job, &state, an_opening(None));
    let settled = request.settled_by(a_model(), Some(Strategy::RetryRequest));
    assert!(settled.is_recovery_continuation());
    assert!(!settled.requires_vision());
    assert!(!settled.sent_ids_only());
    assert_eq!(settled.request_messages, settled.recovery_source_messages);
}

#[test]
fn a_dynamic_tool_a_prior_call_resolved_is_advertised_to_the_next_attempt_and_its_status_row() {
    let config = a_config();
    let job = a_job();
    let mut state = a_state(&config, &job);

    state.selected_dynamic_tools.record(&ToolExecutionResult {
        selected_dynamic_tool: Some(SelectedDynamicTool {
            name: "spy_search".to_owned(),
            schema_json: r#"{"name":"spy_search","description":"Search.","inputSchema":{"type":"object"}}"#.to_owned(),
            mcp_binding: None,
        }),
        ..ToolExecutionResult::success(String::new())
    });

    // `turn_execution.rs` hands this same list to the status row's
    // `StatusRowContext::advertised_dynamic_tool_names`.
    let (_, tool_names) = advertised_dynamic_tool_names(&state.selected_dynamic_tools);
    assert_eq!(
        tool_names,
        vec![ToolName::new("spy_search").expect("a well-formed tool name")],
        "the status row is told the same names a later step's request is (turn_execution.rs:719-725)"
    );

    // The exposure a request built against that state advertises
    // alongside whatever is offered outright (`attempt_request.rs:122`).
    let request = a_request(&config, &job, &state, an_opening(None));
    assert_eq!(
        request.exposure().dynamic(),
        &[trogonai_harness_contracts::provider::DynamicFunctionTool {
            name: ToolName::new("spy_search").expect("a well-formed tool name"),
            description: "Search.".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            mcp_binding: None,
        }],
        "StepToolExposure::decide reads the same accumulator the write side recorded into"
    );

    // And that the request actually carries it, which is the only thing
    // the provider ever sees.
    let sent = request.sent_as(
        ModelId::new("rust-model").expect("a model id"),
        &trogonai_harness_contracts::provider::VerifiedAttachments::none(),
    );
    assert_eq!(
        sent.selected_dynamic
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["spy_search"],
        "a selected tool the exposure holds has to reach the provider request"
    );
}

#[test]
fn images_no_request_can_carry_are_never_encoded_into_a_body() {
    const RAW_BYTES: usize = 12 * 1024 * 1024;
    let job = a_job();
    let config = a_config();
    let state = a_state(&config, &job);
    let attachments: Vec<trogonai_harness_types::ImageAttachment> = (1..=4)
        .map(|id| trogonai_harness_types::ImageAttachment {
            id,
            path: format!("/tmp/shot-{id}.png"),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        })
        .collect();
    let mut held = VerifiedAttachments::none();
    let mut history = Vec::new();
    for attachment in &attachments[..3] {
        history.push(Message::User {
            content: "look".to_owned(),
            images: vec![attachment.clone()],
        });
        history.push(Message::assistant(Some("seen".to_owned()), Vec::new()));
    }
    for attachment in &attachments {
        held.hold(
            attachment.clone(),
            trogonai_harness_images::VerifiedSnapshot::from_admitted(vec![0; RAW_BYTES], "image/png"),
        );
    }
    let mut job = job;
    job.images = vec![attachments[3].clone()];
    job.authorized_image_catalog =
        trogonai_harness_images::ImageCatalog::collect(&[], &attachments).expect("a catalog");
    let native = Capabilities::resolve(
        job.route.model.as_str(),
        Some(&trogonai_harness_gateway::GatewayMetadata {
            features: trogonai_harness_gateway::capabilities::ModelFeatures {
                vision: true,
                file_input: true,
                ..Default::default()
            },
            ..Default::default()
        }),
    );
    let mut request = AttemptRequest::prepare(AttemptRequestInput {
        config: &config,
        job: &job,
        state: &state,
        capabilities: &native,
        opening: an_opening(None),
        messages: GatewayRequestMessages::build(
            &[Message::system("be careful")],
            &[],
            &history,
            Message::User {
                content: job.prompt.clone(),
                images: job.images.clone(),
            },
            &[],
        ),
        checkpoint_assistant_source: "",
        vision_tool_registered: false,
        offered_tools: Vec::new(),
        registry: &trogonai_harness_tooling::Registry::new(),
    })
    .expect("a request that can be laid out");
    let mut encoded_images = Vec::new();

    let fitted = request.fit_images_built_by(
        &held,
        RequestImageLimits {
            max_request_bytes: RequestByteLimit::DEFAULT,
            max_images: 100,
        },
        4096,
        |request, attachments| {
            let sent = request.sent_as(a_model(), attachments);
            encoded_images.push(sent.images.message_indexes().count());
            trogonai_harness_gateway::request_body(&sent).ok()
        },
    );

    assert_eq!(fitted.images_sent(), 1);
    assert_eq!(
        encoded_images.first().copied(),
        Some(1),
        "the first body build encoded every image: {encoded_images:?}"
    );
}

fn lean_request(history: &[Message], current: Message) -> AttemptRequest {
    lean_request_with_suffix(history, current, &[])
}

fn lean_request_with_suffix(history: &[Message], current: Message, suffix: &[Message]) -> AttemptRequest {
    let mut job = a_job();
    job.prompt = current.content().unwrap_or_default().to_owned();
    job.images = match &current {
        Message::User { images, .. } => images.clone(),
        _ => Vec::new(),
    };
    let images: Vec<_> = history
        .iter()
        .chain(std::iter::once(&current))
        .flat_map(|m| match m {
            Message::User { images, .. } => images.clone(),
            _ => Vec::new(),
        })
        .collect();
    job.authorized_image_catalog = trogonai_harness_images::ImageCatalog::collect(&[], &images).expect("catalog");
    let config = a_config();
    let state = a_state(&config, &job);
    let native = Capabilities::resolve(
        job.route.model.as_str(),
        Some(&trogonai_harness_gateway::GatewayMetadata {
            features: trogonai_harness_gateway::capabilities::ModelFeatures {
                vision: true,
                file_input: true,
                ..Default::default()
            },
            ..Default::default()
        }),
    );
    AttemptRequest::prepare(AttemptRequestInput {
        config: &config,
        job: &job,
        state: &state,
        capabilities: &native,
        opening: an_opening(None),
        messages: GatewayRequestMessages::build(&[Message::system("be careful")], &[], history, current, suffix),
        checkpoint_assistant_source: "",
        vision_tool_registered: false,
        offered_tools: Vec::new(),
        registry: &trogonai_harness_tooling::Registry::new(),
    })
    .expect("request")
}

fn dense_shell_snapshot() -> String {
    trogonai_harness_tools::shell::format_snapshot(
        &Snapshot {
            execution_id: "quiet".into(),
            command: "true".into(),
            cwd: "/workspace".into(),
            retained: false,
            state: SnapshotState::Completed(trogonai_harness_tooling::command_contract::CommandStatus::ExitCode(0)),
            backend: Backend::Captured,
            persistence: Persistence::Process,
            output_delta: Vec::new(),
            output_truncated: false,
            output_incomplete: false,
            duration_ms: Some(12),
            output_file: None,
            output_framed_bytes: 0,
            stdout_bytes: 0,
            stderr_bytes: 0,
            error_name: None,
        },
        None,
    )
    .expect("snapshot")
}

#[test]
fn leaner_shell_wire_is_smaller_without_rewriting_canonical_history() {
    let dense = dense_shell_snapshot();
    let id = trogonai_harness_types::ToolCallId::new("quiet").unwrap();
    let name = ToolName::new("shell").unwrap();
    let history = vec![
        Message::user("Run true"),
        Message::assistant(
            None,
            vec![trogonai_harness_types::ToolCall::local(
                id.clone(),
                name.clone(),
                r#"{"command":"true"}"#.into(),
            )],
        ),
        Message::tool_result(id, name, dense.clone(), trogonai_harness_types::ToolStatus::Success),
    ];
    let request = lean_request(&history, Message::user("Continue"));
    let before = request.messages().to_vec();
    let sent = request.sent_as(a_model(), &VerifiedAttachments::none());
    let compact = sent
        .messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult { content, .. } => Some(content),
            _ => None,
        })
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(compact).unwrap();
    assert_eq!(value["state"], "completed");
    assert_eq!(value["exit_code"], 0);
    assert_eq!(value["duration_ms"], 12);
    for key in [
        "output_terminal_safe",
        "backend",
        "persistence",
        "error",
        "signal",
        "output_incomplete",
        "output_truncated",
    ] {
        assert!(value.get(key).is_none(), "{key}: {value}");
    }
    let body = trogonai_harness_gateway::request_body(&sent).unwrap();
    let mut baseline = sent.clone();
    for m in &mut baseline.messages {
        if let Message::ToolResult { content, .. } = m {
            *content = dense.clone();
        }
    }
    let full_body = trogonai_harness_gateway::request_body(&baseline).unwrap();
    assert!(
        body.len() + 100 <= full_body.len(),
        "{} vs {}",
        body.len(),
        full_body.len()
    );
    assert_eq!(request.messages(), before);
    let settled = request.settled_by(a_model(), None);
    assert!(
        settled
            .recovery_source_messages
            .iter()
            .any(|m| m.content() == Some(dense.as_str()))
    );
    assert_eq!(history[2].content(), Some(dense.as_str()));
}

#[test]
fn leaner_shell_projection_requires_matching_local_call_provenance() {
    let dense = dense_shell_snapshot();
    for provider_executed in [false, true] {
        let id = trogonai_harness_types::ToolCallId::new("foreign").unwrap();
        let name = ToolName::new(if provider_executed { "shell" } else { "other" }).unwrap();
        let mut call = trogonai_harness_types::ToolCall::local(id.clone(), name.clone(), "{}".into());
        if provider_executed {
            call.provenance = trogonai_harness_types::chat::Provenance::ProviderExecuted { result: dense.clone() };
        }
        let request = lean_request(
            &[
                Message::assistant(None, vec![call]),
                Message::tool_result(id, name, dense.clone(), trogonai_harness_types::ToolStatus::Success),
            ],
            Message::user("Continue"),
        );
        let sent = request.sent_as(a_model(), &VerifiedAttachments::none());
        assert!(sent.messages.iter().any(|m| m.content() == Some(dense.as_str())));
    }
}

#[test]
fn leaner_image_blocks_keep_real_bodies_bounded_and_reduce_prefix_churn() {
    let attachments: Vec<_> = (1..=24)
        .map(|id| trogonai_harness_types::ImageAttachment {
            id,
            path: format!("/workspace/image-{id}.png"),
            media_type: "image/png".into(),
            snapshot_path: None,
            snapshot_sha256: None,
        })
        .collect();
    let mut held = VerifiedAttachments::none();
    for image in &attachments {
        held.hold(
            image.clone(),
            trogonai_harness_images::VerifiedSnapshot::from_admitted(vec![1; 2048], "image/png"),
        );
    }
    for limits in [
        RequestImageLimits {
            max_request_bytes: RequestByteLimit::new(100_000),
            max_images: 8,
        },
        RequestImageLimits {
            max_request_bytes: RequestByteLimit::new(18_000),
            max_images: 100,
        },
    ] {
        let mut previous_cut = 0;
        let mut changes = 0;
        for count in 1..=attachments.len() {
            let history: Vec<_> = attachments[..count - 1]
                .iter()
                .flat_map(|image| {
                    [
                        Message::User {
                            content: "Look".into(),
                            images: vec![image.clone()],
                        },
                        Message::assistant(Some("Seen".into()), Vec::new()),
                    ]
                })
                .collect();
            let canonical = history.clone();
            let mut request = lean_request(
                &history,
                Message::User {
                    content: "Look".into(),
                    images: vec![attachments[count - 1].clone()],
                },
            );
            let fitted = request.fit_images(&a_model(), &held, limits, 4096);
            let body = fitted.body().expect("serialized request");
            assert!(body.len() <= limits.max_request_bytes.bytes());
            let sent = request.sent_as(a_model(), &held);
            let kept: Vec<_> = sent
                .messages
                .iter()
                .flat_map(|m| match m {
                    Message::User { images, .. } => images.iter().map(|image| image.id).collect(),
                    _ => Vec::new(),
                })
                .collect();
            assert!(kept.contains(&count), "newest image missing");
            let cut = count - kept.len();
            assert!(cut >= previous_cut);
            if cut != previous_cut {
                changes += 1;
            }
            previous_cut = cut;
            assert_eq!(history, canonical);
            let settled = request.settled_by(a_model(), None);
            assert_eq!(
                crate::request_image_budget::request_image_count(&settled.recovery_source_messages),
                count
            );
        }
        if limits.max_images == 8 {
            assert!(changes * 2 <= 16, "prefix changed {changes} times");
        }
    }
}

#[test]
fn leaner_image_rounding_preserves_every_remaining_current_prompt_attachment() {
    let attachments: Vec<_> = (1..=9)
        .map(|id| trogonai_harness_types::ImageAttachment {
            id,
            path: format!("/workspace/image-{id}.png"),
            media_type: "image/png".into(),
            snapshot_path: None,
            snapshot_sha256: None,
        })
        .collect();
    let mut held = VerifiedAttachments::none();
    for image in &attachments {
        held.hold(
            image.clone(),
            trogonai_harness_images::VerifiedSnapshot::from_admitted(vec![1; 2048], "image/png"),
        );
    }
    let history = [
        Message::User {
            content: "Old".into(),
            images: vec![attachments[0].clone()],
        },
        Message::assistant(Some("Seen".into()), Vec::new()),
    ];
    let mut request = lean_request(
        &history,
        Message::User {
            content: "Compare these".into(),
            images: attachments[1..].to_vec(),
        },
    );
    let fitted = request.fit_images(
        &a_model(),
        &held,
        RequestImageLimits {
            max_request_bytes: RequestByteLimit::new(100_000),
            max_images: 8,
        },
        4096,
    );
    assert_eq!(fitted.images_sent(), 8);
    let sent = request.sent_as(a_model(), &held);
    assert!(
        sent.messages
            .iter()
            .any(|m| matches!(m, Message::User { images, .. } if images == &attachments[1..]))
    );
}

#[test]
fn leaner_shell_projection_preserves_unknown_wire_fields_verbatim() {
    let mut canonical: serde_json::Value = serde_json::from_str(&dense_shell_snapshot()).unwrap();
    canonical["future_status_fact"] = serde_json::json!("keep this");
    let canonical = canonical.to_string();
    let id = trogonai_harness_types::ToolCallId::new("future").unwrap();
    let name = ToolName::new("shell").unwrap();
    let request = lean_request(
        &[
            Message::assistant(
                None,
                vec![trogonai_harness_types::ToolCall::local(
                    id.clone(),
                    name.clone(),
                    "{}".into(),
                )],
            ),
            Message::tool_result(id, name, canonical.clone(), trogonai_harness_types::ToolStatus::Success),
        ],
        Message::user("Continue"),
    );
    let sent = request.sent_as(a_model(), &VerifiedAttachments::none());
    assert!(sent.messages.iter().any(|m| m.content() == Some(canonical.as_str())));
}
#[test]
fn leaner_image_rounding_preserves_current_turn_tool_images() {
    check_current_tool_images(false);
}

#[test]
fn leaner_image_rounding_respects_the_owned_prompt_before_a_later_user_note() {
    check_current_tool_images(true);
}

fn check_current_tool_images(later_user_note: bool) {
    let id = trogonai_harness_types::ToolCallId::new("current-images").unwrap();
    let name = ToolName::new("read_file").unwrap();
    let current = Message::user("Read these images");
    let mut suffix = vec![
        Message::assistant(
            None,
            vec![trogonai_harness_types::ToolCall::local(
                id.clone(),
                name.clone(),
                "{}".into(),
            )],
        ),
        Message::tool_result(id, name, "Images", trogonai_harness_types::ToolStatus::Success).remembering(
            ToolResultMemory::inline(6, 6, false)
                .saving_images("current-images")
                .carrying(vec![
                    trogonai_harness_types::ToolImage {
                        data: "AQID".into(),
                        mime_type: "image/png".into(),
                    };
                    9
                ]),
        ),
    ];
    if later_user_note {
        suffix.push(Message::user("A later runtime note"));
    }
    let mut request = lean_request_with_suffix(&[], current, &suffix);
    let fitted = request.fit_images(
        &a_model(),
        &VerifiedAttachments::none(),
        RequestImageLimits {
            max_request_bytes: RequestByteLimit::new(100_000),
            max_images: 8,
        },
        4096,
    );
    assert_eq!(fitted.images_sent(), 8);
    let sent = request.sent_as(a_model(), &VerifiedAttachments::none());
    assert_eq!(crate::request_image_budget::request_image_count(&sent.messages), 8);
    assert!(trogonai_harness_gateway::request_body(&sent).unwrap().len() <= 100_000);
    assert_eq!(crate::request_image_budget::request_image_count(&suffix), 9);
}

#[test]
fn leaner_shell_projection_retains_session_and_uncertain_output_facts() {
    let canonical = trogonai_harness_tools::shell::format_snapshot(
        &Snapshot {
            execution_id: "held-run".into(),
            command: "work".into(),
            cwd: "/workspace".into(),
            retained: true,
            state: SnapshotState::Stopped(Some(CommandStatus::Indeterminate)),
            backend: Backend::Tty,
            persistence: Persistence::Session,
            output_delta: b"kept output".to_vec(),
            output_truncated: true,
            output_incomplete: true,
            duration_ms: Some(0),
            output_file: Some("retained-output.log".into()),
            output_framed_bytes: 11,
            stdout_bytes: 11,
            stderr_bytes: 0,
            error_name: Some("OutputIncomplete".into()),
        },
        Some(0),
    )
    .expect("canonical observation");
    let id = trogonai_harness_types::ToolCallId::new("held-run").unwrap();
    let name = ToolName::new("shell").unwrap();
    let history = [
        Message::assistant(
            None,
            vec![trogonai_harness_types::ToolCall::local(
                id.clone(),
                name.clone(),
                "{}".into(),
            )],
        ),
        Message::tool_result(id, name, canonical.clone(), trogonai_harness_types::ToolStatus::Error),
    ];
    let request = lean_request(&history, Message::user("Inspect the uncertain result"));
    let sent = request.sent_as(a_model(), &VerifiedAttachments::none());
    let projected = sent
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult { content, .. } => Some(content),
            _ => None,
        })
        .unwrap();
    let projected: serde_json::Value = serde_json::from_str(projected).unwrap();
    let original: serde_json::Value = serde_json::from_str(&canonical).unwrap();
    for key in [
        "session_id",
        "state",
        "backend",
        "persistence",
        "output_truncated",
        "output_incomplete",
        "output_terminal_safe",
        "full_output_handle",
        "termination_indeterminate",
        "duration_ms",
        "accepted_bytes",
        "error",
        "retry_guidance",
        "output_delta",
    ] {
        assert_eq!(projected[key], original[key], "{key}");
    }
    assert!(
        trogonai_harness_gateway::request_body(&sent)
            .unwrap()
            .contains("held-run")
    );
    assert_eq!(history[1].content(), Some(canonical.as_str()));
}

fn shell_turn(id: &str, command: &str, output: &str) -> [Message; 2] {
    let call_id = trogonai_harness_types::ToolCallId::new(id).expect("call id");
    let canonical = serde_json::json!({
        "session_id": null, "state": "completed", "backend": "captured", "persistence": "process",
        "output_truncated": false, "output_incomplete": false, "output_terminal_safe": true,
        "full_output_handle": null, "exit_code": 0, "signal": null, "termination_indeterminate": false,
        "duration_ms": 10, "accepted_bytes": null, "error": null, "retry_guidance": null, "output_delta": output,
    })
    .to_string();
    [
        Message::Assistant {
            content: None,
            tool_calls: vec![trogonai_harness_types::ToolCall::local(
                call_id.clone(),
                ToolName::new("shell").expect("tool name"),
                serde_json::json!({"action": "run", "command": command}).to_string(),
            )],
            provider_replay: None,
            standalone_response: false,
        },
        Message::ToolResult {
            tool_call_id: call_id,
            tool_name: ToolName::new("shell").expect("tool name"),
            content: canonical,
            status: trogonai_harness_types::ToolStatus::Success,
            memory: None,
            created_at: None,
        },
    ]
}

#[test]
fn shell_results_are_rewritten_by_what_their_own_command_did() {
    let log = "test_a ... ok\ntest_b ... ok\ntest_c ... ok\ntest_d ... ok\n";
    let mut messages: Vec<Message> = shell_turn("run", "pytest -v", log)
        .into_iter()
        .chain(shell_turn("read", "cat out.txt", log))
        .collect();

    project_model_shell_results(&mut messages);

    let output = |index: usize| {
        let Message::ToolResult { content, .. } = &messages[index] else {
            panic!("tool result");
        };
        serde_json::from_str::<serde_json::Value>(content).expect("json")["output_delta"].clone()
    };
    assert!(output(1).as_str().unwrap().contains("passing tests omitted"));
    assert_eq!(output(3), log);
}

/// A tool that reads and may run beside its peers, as an MCP read the server marks read-only does.
struct ParallelRead(trogonai_harness_contracts::ToolSpec);

#[async_trait::async_trait(?Send)]
impl trogonai_harness_contracts::Tool for ParallelRead {
    fn spec(&self) -> &trogonai_harness_contracts::ToolSpec {
        &self.0
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
        _context: &trogonai_harness_contracts::ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        Ok(trogonai_harness_contracts::ToolOutcome::text(""))
    }

    fn runs_in_parallel(&self) -> bool {
        true
    }
}

/// The request sent after one step in which the model called `tool`, a
/// parallel-safe read, once per `(call id, arguments, answer)`.
fn a_request_after_one_read_step(tool: &str, calls: &[(&str, &str, &str)]) -> AttemptRequest {
    let (registry, history) = read_step(tool, calls);
    request_after_step(&a_config(), &registry, &history)
}

fn read_step(tool: &str, calls: &[(&str, &str, &str)]) -> (Registry, Vec<Message>) {
    let tool = ToolName::new(tool).expect("a tool name");
    let mut registry = trogonai_harness_tooling::Registry::new();
    registry
        .register(std::sync::Arc::new(ParallelRead(
            trogonai_harness_contracts::ToolSpec {
                name: tool.clone(),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
                risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
                permission_category: None,
            },
        )))
        .expect("one tool");
    let id = |raw: &str| trogonai_harness_types::ToolCallId::new(raw).expect("a call id");
    let mut history = vec![
        Message::user("look it up"),
        Message::assistant(
            None,
            calls
                .iter()
                .map(|(raw, arguments, _)| {
                    trogonai_harness_types::ToolCall::local(id(raw), tool.clone(), (*arguments).to_owned())
                })
                .collect(),
        ),
    ];
    history.extend(calls.iter().map(|(raw, _, answer)| {
        Message::tool_result(
            id(raw),
            tool.clone(),
            *answer,
            trogonai_harness_types::ToolStatus::Success,
        )
    }));

    (registry, history)
}

fn request_after_step(config: &RuntimeConfig, registry: &Registry, history: &[Message]) -> AttemptRequest {
    let job = a_job();
    let state = a_state(config, &job);
    AttemptRequest::prepare(AttemptRequestInput {
        config,
        job: &job,
        state: &state,
        capabilities: &Capabilities::for_model(job.route.model.as_str()),
        opening: an_opening(None),
        messages: GatewayRequestMessages::build(
            &[Message::system("be careful")],
            &[],
            history,
            Message::user(&job.prompt),
            &[],
        ),
        checkpoint_assistant_source: "",
        vision_tool_registered: false,
        offered_tools: Vec::new(),
        registry,
    })
    .expect("a request that can be laid out")
}

fn sent_call_ids(request: &AttemptRequest) -> Vec<&str> {
    request
        .messages()
        .iter()
        .flat_map(|message| match message {
            Message::Assistant { tool_calls, .. } => tool_calls.iter().map(|call| call.id.as_str()).collect(),
            _ => Vec::new(),
        })
        .collect()
}

fn sent_results(request: &AttemptRequest) -> Vec<(&str, &str)> {
    request
        .messages()
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult {
                tool_call_id, content, ..
            } => Some((tool_call_id.as_str(), content.as_str())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_burst_of_one_read_goes_out_once_with_a_note_of_the_copies() {
    let request = a_request_after_one_read_step(
        "get_iban",
        &[("c1", "{}", "DE89"), ("c2", "{}", "DE89"), ("c3", "{}", "DE89")],
    );

    let results = sent_results(&request);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(results[0].1.contains("asked 3 times"), "{results:?}");
    assert_eq!(sent_call_ids(&request).len(), 1);
}

#[test]
fn several_distinct_reads_in_one_step_all_go_out_paired_in_the_order_asked() {
    // Two ranges of one file and a second file: what a model told to batch its
    // reads asks for in one step. None of them repeats another.
    let request = a_request_after_one_read_step(
        "read_file",
        &[
            (
                "r1",
                r#"{"path":"src/a.py","start_line":1,"line_count":120}"#,
                "a 1-120",
            ),
            (
                "r2",
                r#"{"path":"src/a.py","start_line":121,"line_count":120}"#,
                "a 121-240",
            ),
            ("r3", r#"{"path":"src/b.py"}"#, "b whole"),
        ],
    );

    assert_eq!(
        sent_call_ids(&request),
        ["r1", "r2", "r3"],
        "every call of the step is sent, in model order"
    );
    assert_eq!(
        sent_results(&request),
        [("r1", "a 1-120"), ("r2", "a 121-240"), ("r3", "b whole")],
        "each read keeps its own answer, paired with its call"
    );
}

/// A recovery attempt whose turn ends on a tool result.
fn a_recovery_after_a_tool_result() -> AttemptRequest {
    let config = a_config();
    let job = a_job();
    let mut state = a_state(&config, &job);
    state.recovery.strategy = Some(Strategy::ContinueResponse);
    let id = trogonai_harness_types::ToolCallId::new("listing").expect("a call id");
    let name = ToolName::new("list_files").expect("a tool name");
    let suffix = [
        Message::assistant(
            None,
            vec![trogonai_harness_types::ToolCall::local(
                id.clone(),
                name.clone(),
                "{}".into(),
            )],
        ),
        Message::tool_result(id, name, "a.txt b.txt", trogonai_harness_types::ToolStatus::Success),
    ];
    AttemptRequest::prepare(AttemptRequestInput {
        config: &config,
        job: &job,
        state: &state,
        capabilities: &Capabilities::for_model(job.route.model.as_str()),
        opening: an_opening(None),
        messages: GatewayRequestMessages::build(
            &[Message::system("be careful")],
            &[],
            &[],
            Message::user(&job.prompt),
            &suffix,
        ),
        checkpoint_assistant_source: "half an answer",
        vision_tool_registered: false,
        offered_tools: Vec::new(),
        registry: &trogonai_harness_tooling::Registry::new(),
    })
    .expect("a request that can be laid out")
}

/// Asserts the tool's output went out as its own unaltered JSON string, with
/// the recovery note after it rather than inside it.
fn assert_note_beside_result(route: &str, body: &str) {
    let output = body
        .find("\"a.txt b.txt\"")
        .unwrap_or_else(|| unreachable!("{route}: the tool output was altered: {body}"));
    let note = body
        .find("context-note")
        .unwrap_or_else(|| unreachable!("{route}: the recovery note is missing: {body}"));
    assert!(output < note, "{route}: the note precedes the tool output: {body}");
}

#[test]
fn a_recovery_note_rides_beside_the_tool_result_not_inside_it() {
    let request = a_recovery_after_a_tool_result();
    let messages = request.messages();
    let result = messages
        .iter()
        .position(|message| matches!(message, Message::ToolResult { .. }))
        .expect("the tool result is sent");
    assert_eq!(messages[result].content(), Some("a.txt b.txt"));
    assert!(matches!(messages[result + 1], Message::User { .. }));
    assert!(
        messages[result + 1]
            .content()
            .is_some_and(|text| text.contains("<context-note") && text.contains("half an answer"))
    );
}

#[test]
fn a_recovery_note_stays_out_of_the_tool_result_on_every_route() {
    let request = a_recovery_after_a_tool_result();
    let sent = request.sent_as(a_model(), &VerifiedAttachments::none());

    let gateway = trogonai_harness_gateway::request_body(&sent).expect("a gateway body");
    assert_note_beside_result("gateway", &gateway);

    let (instructions, conversation): (Vec<_>, Vec<_>) = sent
        .messages
        .iter()
        .cloned()
        .partition(|message| matches!(message, Message::System { .. }));
    let data = trogonai_harness_contracts::provider::RequestData {
        model: sent.model.clone(),
        instructions,
        messages: conversation,
        tools: trogonai_harness_contracts::provider::ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: trogonai_harness_contracts::provider::RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    };

    let anthropic = trogonai_harness_gateway::anthropic_messages_protocol::build_request(
        &data,
        &trogonai_harness_gateway::anthropic_messages_protocol::Options {
            provider: ProviderSelection {
                provider: ProviderId::parse("anthropic").expect("a provider"),
                model: sent.model.clone(),
            },
            supports_vision: false,
            thinking: trogonai_harness_gateway::ThinkingMode::default(),
            thinking_binding: trogonai_harness_gateway::ThinkingBinding::default(),
            refusal_fallback: trogonai_harness_gateway::RefusalFallback::default(),
            cache_ttl: trogonai_harness_gateway::CacheTtl::default(),
            model_max_tokens: None,
            tool_search: false,
            replay_thinking: true,
        },
    )
    .expect("an anthropic body");
    assert_note_beside_result("anthropic", &anthropic.body);
    let wire: serde_json::Value = serde_json::from_str(&anthropic.body).expect("json");
    let last = wire["messages"]
        .as_array()
        .and_then(|turns| turns.last())
        .expect("a last turn");
    assert_eq!(last["role"], "user");
    let blocks = last["content"].as_array().expect("blocks");
    assert_eq!(blocks.first().map(|block| &block["type"]), Some(&"tool_result".into()));
    assert_eq!(blocks.last().map(|block| &block["type"]), Some(&"text".into()));

    let chat = trogonai_harness_gateway::chat_completions_protocol::build_request(
        &data,
        trogonai_harness_gateway::chat_completions_protocol::Options::default(),
    )
    .expect("a chat completions body");
    assert_note_beside_result("chat-completions", &chat);

    // The Responses encoder is private to the gateway; its own tests cover
    // a note placed after a tool result.
}

#[test]
fn presentation_policy_orders_offered_tools_and_can_only_disable_cache_markers() {
    let mut config = a_config();
    config.prompt_cache_key = ResponsesCacheKey::new(&"a".repeat(32));
    let job = a_job();
    let state = a_state(&config, &job);
    let mut first = a_read_file_tool();
    first.name = ToolName::new("alpha").expect("tool name");
    let offered = vec![a_read_file_tool(), first];
    let ordinary = a_request_offering(&config, &job, &state, an_opening(None), offered.clone());
    assert_eq!(ordinary.exposure().tools(), offered);
    assert!(ordinary.provider_options().prompt_caching);
    assert!(ordinary.provider_options().prompt_cache_key.is_some());
    config.request_policy.disable_prompt_caching = true;
    config.request_policy.tools = config.request_policy.tools.with_order(ToolSchemaOrder::CanonicalName);
    let request = a_request_offering(
        &config,
        &job,
        &state,
        an_opening(Some(LastWord::StepLimitWrapUp)),
        offered.clone(),
    );
    assert!(!request.provider_options().prompt_caching);
    assert!(request.provider_options().prompt_cache_key.is_none());
    assert_eq!(request.exposure().tools(), &[offered[1].clone(), offered[0].clone()]);
    assert_eq!(request.exposure().choice(), &ToolChoice::None);
}

#[test]
fn a_host_can_disable_duplicate_read_coalescing() {
    let (registry, history) = read_step("get_iban", &[("a", "{}", "DE89"), ("b", "{}", "DE89")]);
    let mut config = a_config();
    config.request_policy.duplicate_reads = DuplicateReadPolicy::DEFAULT.without_coalescing();
    let request = request_after_step(&config, &registry, &history);
    assert_eq!(sent_call_ids(&request), ["a", "b"]);
    assert_eq!(sent_results(&request), [("a", "DE89"), ("b", "DE89")]);
}

#[test]
fn a_host_can_require_more_than_two_identical_reads_before_folding() {
    let mut config = a_config();
    config.request_policy.duplicate_reads = DuplicateReadPolicy::DEFAULT.with_minimum_copies(3);
    let calls = [("a", "{}", "DE89"), ("b", "{}", "DE89"), ("c", "{}", "DE89")];
    let (registry, pair) = read_step("get_iban", &calls[..2]);
    let two = request_after_step(&config, &registry, &pair);
    assert_eq!(sent_call_ids(&two), ["a", "b"]);
    assert_eq!(sent_results(&two), [("a", "DE89"), ("b", "DE89")]);

    let (_, triple) = read_step("get_iban", &calls);
    let three = request_after_step(&config, &registry, &triple);
    assert_eq!(sent_call_ids(&three), ["a"]);
    let results = sent_results(&three);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "a");
    assert!(results[0].1.contains("asked 3 times"));
}

#[test]
fn an_uncertain_replay_is_not_folded_even_when_the_arguments_match() {
    let (_, history) = read_step("read_inbox", &[("a", "{}", "one"), ("b", "{}", "one")]);
    let request = request_after_step(&a_config(), &Registry::new(), &history);
    assert_eq!(sent_call_ids(&request), ["a", "b"]);
    assert_eq!(sent_results(&request), [("a", "one"), ("b", "one")]);
}

#[test]
fn a_copy_with_a_missing_answer_is_not_counted_toward_the_threshold() {
    let mut config = a_config();
    config.request_policy.duplicate_reads = DuplicateReadPolicy::DEFAULT.with_minimum_copies(3);
    let (registry, mut history) = read_step(
        "get_iban",
        &[("a", "{}", "DE89"), ("b", "{}", "DE89"), ("c", "{}", "DE89")],
    );
    history.pop();
    let request = request_after_step(&config, &registry, &history);
    assert_eq!(sent_call_ids(&request), ["a", "b", "c"]);
    assert_eq!(sent_results(&request), [("a", "DE89"), ("b", "DE89")]);
}

#[test]
fn schema_ordering_preserves_arrays_and_caps_after_sorting() {
    let mut config = a_config();
    config.request_policy.tools = config
        .request_policy
        .tools
        .with_order(ToolSchemaOrder::CanonicalName)
        .with_schema_keys(SchemaKeyOrder::CanonicalLexicographic)
        .with_max_dynamic_tools(Some(1));
    assert_eq!(config.request_policy.tools.max_dynamic_tools(), Some(1));
    let job = a_job();
    let mut state = a_state(&config, &job);
    for name in ["zeta", "alpha"] {
        state.selected_dynamic_tools.record(&ToolExecutionResult {
            selected_dynamic_tool: Some(SelectedDynamicTool {
                name: name.to_owned(),
                schema_json: serde_json::json!({
                    "name": name,
                    "description": name,
                    "inputSchema": {"properties": {"z":true, "a":false}, "enum":["z", "a"]},
                })
                .to_string(),
                mcp_binding: None,
            }),
            ..ToolExecutionResult::success(String::new())
        });
    }
    let request = a_request(&config, &job, &state, an_opening(None));
    let dynamic = request.exposure().dynamic();
    assert_eq!(dynamic.len(), 1);
    assert_eq!(dynamic[0].name.as_str(), "alpha");
    assert_eq!(
        dynamic[0].input_schema.to_string(),
        r#"{"enum":["z","a"],"properties":{"a":false,"z":true}}"#
    );
}

#[test]
fn omitting_superseded_snapshots_preserves_prompt_and_latest_context() {
    let snapshot = |value: &str| Message::ContextNote {
        note: ContextNote {
            kind: ContextNoteKind::RuntimeContext(CapturedRuntimeContext {
                fixed: Vec::new(),
                current: vec![value.to_owned()],
            }),
            sources: Vec::new(),
            text: String::new(),
        },
    };
    let suffix = [snapshot("superseded-snapshot"), snapshot("latest-snapshot")];
    let mut config = a_config();
    config.request_policy.omit_superseded_context = true;
    let mut state = a_state(&config, &a_job());
    let request = state.open_request(
        &config,
        &StepOverlay::default(),
        StepRequestInput {
            stable_prefix: &[Message::system("required")],
            durable_history: &[],
            current_user_message: &Message::user("current prompt"),
            within_turn_suffix: &suffix,
        },
        &Tracer::disabled(),
    );
    assert_eq!(request.current_user_message_index(), 1);
    let rendered = format!("{:?}", request.messages());
    assert!(rendered.contains("current prompt"));
    assert!(rendered.contains("latest-snapshot"), "{rendered}");
    assert!(!rendered.contains("superseded-snapshot"));
}

#[test]
fn a_read_without_its_first_answer_cannot_absorb_a_later_result() {
    let (registry, mut history) = read_step("read_inbox", &[("first", "{}", "one"), ("second", "{}", "one")]);
    history.remove(2);
    let request = request_after_step(&a_config(), &registry, &history);
    assert_eq!(sent_call_ids(&request), ["first", "second"]);
    assert_eq!(sent_results(&request), [("second", "one")]);
}

#[test]
fn replay_keeps_the_specific_read_it_names_while_unreferenced_copies_fold() {
    let (registry, mut history) = read_step(
        "read_inbox",
        &[("first", "{}", "one"), ("bound", "{}", "one"), ("last", "{}", "one")],
    );
    let Message::Assistant { provider_replay, .. } = &mut history[1] else {
        panic!("expected an assistant read step");
    };
    *provider_replay = Some(ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Gateway,
            model: a_model(),
        },
        parts_json: r#"[{"id":"bound"}]"#.to_owned(),
    });
    let request = request_after_step(&a_config(), &registry, &history);
    assert_eq!(sent_call_ids(&request), ["first", "bound"]);
    let results = sent_results(&request);
    assert_eq!(results.len(), 2);
    assert!(results[0].1.contains("asked 2 times"));
    assert_eq!(results[1], ("bound", "one"));
}

#[test]
fn risk_order_breaks_ties_by_name_and_preserves_the_offered_permissions() {
    let mut config = a_config();
    config.request_policy.tools = config
        .request_policy
        .tools
        .with_order(ToolSchemaOrder::RiskThenName)
        .with_schema_keys(SchemaKeyOrder::CanonicalLexicographic);
    assert_eq!(config.request_policy.tools.order(), ToolSchemaOrder::RiskThenName);
    assert_eq!(
        config.request_policy.tools.schema_keys(),
        SchemaKeyOrder::CanonicalLexicographic
    );
    let job = a_job();
    let state = a_state(&config, &job);
    let offered = [
        ("delete", ToolRisk::Irreversible),
        ("view", ToolRisk::ReadOnly),
        ("edit", ToolRisk::Reversible),
        ("inspect", ToolRisk::ReadOnly),
    ]
    .map(|(name, risk)| ToolSpec {
        name: ToolName::new(name).expect("tool name"),
        risk,
        input_schema: serde_json::json!({"type":"object","properties":{"z":true,"a":false}}),
        ..a_read_file_tool()
    });
    let request = a_request_offering(&config, &job, &state, an_opening(None), offered.to_vec());
    let tools = request.exposure().tools();
    assert_eq!(tools.len(), offered.len());
    for (tool, index) in tools.iter().zip([3, 1, 2, 0]) {
        assert_eq!(tool, &offered[index]);
        assert_eq!(
            tool.input_schema.to_string(),
            r#"{"properties":{"a":false,"z":true},"type":"object"}"#
        );
    }
}

#[test]
fn skills_can_precede_guidance_without_displacing_the_system_instructions() {
    let preamble = SystemPreamble {
        system_prompt: "system".to_owned(),
        custom_tool_guidance: "guidance".to_owned(),
        skills_section: "skills".to_owned(),
        ..SystemPreamble::default()
    };
    assert_eq!(
        preamble.ordered_prefix(true),
        ["system", "skills", "guidance"].map(Message::system)
    );
    assert_eq!(
        preamble.stable_prefix(),
        ["system", "guidance", "skills"].map(Message::system)
    );
}

#[test]
fn omitting_superseded_context_keeps_an_ordinary_exchange_without_snapshots() {
    let suffix = [Message::assistant(Some("answer".to_owned()), Vec::new())];
    let request = GatewayRequestMessages::project_request(&[], &[], &[], Message::user("question"), &suffix, true);
    assert_eq!(request.messages(), &[Message::user("question"), suffix[0].clone()]);
}

#[test]
fn omitting_git_metadata_keeps_workspace_identity_without_branch_or_remote() {
    let ordinary = transient_context(RuntimeContextPolicy::DEFAULT);
    assert!(ordinary.contains("git_branch: main"));
    assert!(ordinary.contains("github_repo:"));
    let text = transient_context(RuntimeContextPolicy::DEFAULT.with_include_git_metadata(false));
    assert!(text.contains("workspace_root: /repo"));
    assert!(text.contains("git_available: false"));
    assert!(!text.contains("git_branch:"));
    assert!(!text.contains("github_repo:"));
}

fn transient_context(policy: RuntimeContextPolicy) -> String {
    let files = MemoryFileSystem::new()
        .with_file("/repo/.git/HEAD", "ref: refs/heads/main\n")
        .with_file(
            "/repo/.git/config",
            "[remote \"origin\"]\n\turl = git@github.com:TrogonStack/trogonai.git\n",
        );
    let provider = DefaultContextProvider::new(
        Arc::new(memory_host_builder(files).with_working_directory("/repo").build()),
        Arc::new(MapEnvironment::new()),
        Arc::new(Tracer::disabled()),
        TargetOs::MacOs,
        None,
    )
    .with_runtime_context(policy);
    let root = |path: &str| WorkspaceRoot::new(path).expect("absolute fixture root");
    let scope = AccessScope::new(root("/repo"), [root("/first"), root("/second")]);
    let mut tracker = ChangeTracker::new();
    for path in ["tests/one.test.ts", "tests/two.test.ts"] {
        tracker.record(
            SystemTime::UNIX_EPOCH,
            FileChange::Written {
                path: PathBuf::from(path),
                previous: Preimage::Absent,
            },
        );
    }
    let mut messages = Vec::new();
    block_on(provider.append_transient(
        &TransientContextInput {
            workspace_root: Path::new("/repo"),
            host_workspace: None,
            access_scope: Some(&scope),
            interactivity: Interactivity::Noninteractive,
            permission_mode: PermissionMode::Ask,
            tracker: Some(&tracker),
            history: SessionRuntime::new(8).history(),
            stale_shell_handles: true,
        },
        &mut messages,
    ));
    request_after_step(&a_config(), &Registry::new(), &messages)
        .messages()
        .iter()
        .filter_map(Message::content)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_host_can_bound_advisory_lists_without_hiding_the_count_of_changes() {
    let policy = RuntimeContextPolicy::DEFAULT
        .with_max_named_test_files(1)
        .with_max_additional_directories(Some(1));
    let notes = transient_context(policy);
    assert!(notes.contains("- /first\n"));
    assert!(!notes.contains("/second"));
    assert!(notes.contains("omitted_additional_directories=1"));
    assert!(notes.contains("tracked_changes=2"));
    assert!(notes.contains("tests/one.test.ts"));
    assert!(!notes.contains("tests/two.test.ts"));
    assert_eq!(
        policy.with_max_named_test_files(usize::MAX).max_named_test_files(),
        RuntimeContextPolicy::DEFAULT.max_named_test_files()
    );
}

#[test]
fn disabling_advisories_preserves_workspace_identity_and_mandatory_guidance() {
    let policy = RuntimeContextPolicy::DEFAULT
        .with_include_git_metadata(false)
        .with_include_workspace_access_summary(false)
        .with_include_focused_verification(false);
    let notes = transient_context(policy);
    assert!(notes.contains("workspace_root: /repo"));
    assert!(notes.contains("noninteractive run"));
    assert!(notes.contains("permission mode is ask"));
    assert!(notes.contains(STALE_SHELL_HANDLES_CONTEXT));
    assert!(!notes.contains("git_branch:"));
    assert!(!notes.contains("additional directories"));
    assert!(!notes.contains("tracked_changes"));
}
