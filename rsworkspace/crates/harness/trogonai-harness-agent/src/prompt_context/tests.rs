use trogonai_harness_types::ToolCall;
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind, PersistedContextNote};

use super::*;
use crate::permission_recovery::PERMISSION_RECOVERY_FINAL_GUIDANCE;
use crate::runtime_deps::ParentTurnDeliveryAck;
use std::num::NonZeroU32;
use trogonai_harness_gateway::{GatewayMetadata, ModelFeatures, Reasoning};

fn capabilities(context_window: Option<u32>, max_output_tokens: Option<u32>) -> Capabilities {
    Capabilities::resolve(
        "acme/nonexistent",
        Some(&GatewayMetadata {
            reasoning: Reasoning::default(),
            features: ModelFeatures::default(),
            context_window: context_window.and_then(NonZeroU32::new),
            max_output_tokens: max_output_tokens.and_then(NonZeroU32::new),
        }),
    )
}

fn prepared(content: &str) -> PreparedParentTurnContext {
    PreparedParentTurnContext {
        content: content.to_owned(),
        acknowledgements: vec![ParentTurnDeliveryAck {
            child_id: "child-1".to_owned(),
            target_session_id: "r-session".to_owned(),
            through_sequence: 4,
            delivery_id: "d1".to_owned(),
            start_offset: 0,
            end_offset: 12,
            total_bytes: 12,
            discovery_start_offset: None,
            discovery_next_offset: None,
        }],
    }
}

#[test]
fn what_a_parent_turn_produced_is_shown_to_the_model_as_context() {
    let mut messages = vec![Message::system("you are trogonai")];
    let state = append_parent_turn_context(Some(prepared("the child said so")), &mut messages);

    assert_eq!(messages.len(), 2);
    assert!(matches!(
        &messages[1],
        Message::ContextNote { note } if note.text == "the child said so"
    ));
    assert_eq!(state.pending().len(), 1);
}

#[test]
fn a_parent_turn_that_produced_nothing_is_not_shown_and_owes_nothing() {
    for prepared in [None, Some(prepared(""))] {
        let mut messages = vec![Message::system("you are trogonai")];
        let state = append_parent_turn_context(prepared, &mut messages);

        assert_eq!(messages.len(), 1);
        assert!(state.pending().is_empty());
        assert!(!state.is_acknowledged());
    }
}

#[test]
fn the_budget_reserves_the_output_capacity_it_knows_about() {
    let cases: [(Option<u32>, Option<u32>, usize); 9] = [
        (Some(128_000), Some(32_000), 24_000),
        (Some(256_000), Some(64_000), 48_000),
        (Some(1_000_000), Some(128_000), 218_000),
        (Some(512_000), None, 119_808),
        (None, Some(32_000), DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS),
        (Some(32_000), Some(32_000), 7_000),
        (Some(32_000), Some(64_000), 7_000),
        (Some(1_048_576), Some(1_048_576), 253_952),
        (Some(7), Some(7), 1),
    ];
    for (context_window, max_output_tokens, expected) in cases {
        assert_eq!(
            history_context_budget_tokens(&capabilities(context_window, max_output_tokens)),
            expected,
            "window {context_window:?} output {max_output_tokens:?}"
        );
    }
    assert_eq!(
        history_context_budget_tokens(&Capabilities::default()),
        DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS
    );
}

#[test]
fn the_overlay_sits_between_the_stable_prefix_and_the_history() {
    let messages = build_gateway_messages(
        &[
            Message::system("stable system prompt"),
            Message::system("stable project context"),
        ],
        &[Message::system("volatile runtime overlay")],
        &[
            Message::user("history user prompt"),
            Message::assistant(Some("history assistant answer".to_owned()), Vec::new()),
        ],
        Message::user("current user prompt"),
        &[Message::assistant(Some("within turn assistant".to_owned()), Vec::new())],
    );

    assert_eq!(messages.len(), 7);
    assert_eq!(
        messages[2],
        Message::system("volatile runtime overlay"),
        "the overlay follows the prefix it can contradict and precedes the history"
    );
    assert_eq!(messages[3], Message::user("history user prompt"));
    assert_eq!(messages[5], Message::user("current user prompt"));
}

#[test]
fn an_absent_overlay_leaves_the_prefix_next_to_the_prompt() {
    let messages = build_gateway_messages(&[Message::system("stable")], &[], &[], Message::user("now"), &[]);
    assert_eq!(messages, vec![Message::system("stable"), Message::user("now")]);
}

#[test]
fn a_request_knows_where_the_prompt_it_answers_sits() {
    let request = GatewayRequestMessages::build(
        &[Message::system("stable")],
        &[Message::system("overlay")],
        &[Message::user("earlier"), Message::system("summary")],
        Message::user("now"),
        &[Message::system("suffix")],
    );

    assert_eq!(request.current_user_message_index(), 4);
    assert_eq!(
        request.messages()[request.current_user_message_index()],
        Message::user("now")
    );
}

#[test]
fn a_request_carrying_nothing_but_the_prompt_starts_with_it() {
    let request = GatewayRequestMessages::build(&[], &[], &[], Message::user("now"), &[]);

    assert_eq!(request.current_user_message_index(), 0);
    assert_eq!(request.into_messages(), vec![Message::user("now")]);
}

#[derive(Debug)]
struct Machine {
    says: &'static str,
}

#[async_trait::async_trait(?Send)]
impl SurfaceContext for Machine {
    async fn append_current(&self, messages: &mut Vec<Message>) {
        messages.push(Message::system(self.says.to_owned()));
    }
}

fn skills_preamble(explicit: &str) -> SystemPreamble {
    SystemPreamble {
        explicit_skills_section: explicit.to_owned(),
        ..SystemPreamble::default()
    }
}

fn system_texts(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| match message {
            Message::System { content, .. } => content.as_str(),
            Message::ContextNote { note } => note.text.as_str(),
            _ => "not context",
        })
        .collect()
}

#[test]
fn a_step_re_sends_what_may_have_moved_since_the_last_one() {
    let overlay = futures_executor::block_on(step_overlay(
        &skills_preamble("use the release skill"),
        None,
        &Machine {
            says: "one job is still running",
        },
        Some(prepared("the child finished")),
    ));
    assert_eq!(
        system_texts(overlay.messages()),
        vec!["one job is still running", "the child finished",]
    );
}

#[test]
fn a_step_with_recovery_room_left_is_not_told_to_stop_calling_tools() {
    let overlay = futures_executor::block_on(step_overlay(
        &SystemPreamble::default(),
        None,
        &Machine {
            says: "nothing is running",
        },
        None,
    ));
    assert_eq!(system_texts(overlay.messages()), vec!["nothing is running"]);
}

#[test]
fn a_step_recovery_has_no_room_left_for_is_told_so_before_anything_else() {
    let overlay = futures_executor::block_on(step_overlay(
        &SystemPreamble::default(),
        Some(LastWord::PermissionRecovery),
        &Machine {
            says: "nothing is running",
        },
        None,
    ));
    assert_eq!(
        system_texts(overlay.messages()),
        vec![PERMISSION_RECOVERY_FINAL_GUIDANCE, "nothing is running"]
    );
}

#[test]
fn an_overlay_carrying_a_parent_turn_owes_it_an_acknowledgement() {
    let mut overlay = futures_executor::block_on(step_overlay(
        &SystemPreamble::default(),
        None,
        &Machine {
            says: "nothing is running",
        },
        Some(prepared("the child finished")),
    ));
    assert_eq!(overlay.take_parent_turn_delivery().pending().len(), 1);
}

#[test]
fn an_overlay_carrying_no_parent_turn_owes_nothing() {
    let mut overlay = futures_executor::block_on(step_overlay(
        &SystemPreamble::default(),
        None,
        &Machine {
            says: "nothing is running",
        },
        None,
    ));
    assert!(overlay.take_parent_turn_delivery().pending().is_empty());
}

#[test]
fn usable_input_tokens_reserve_output_capacity() {
    assert_eq!(
        usable_input_tokens(&capabilities(Some(128_000), Some(32_000))),
        Some(96_000)
    );
    assert_eq!(
        usable_input_tokens(&capabilities(Some(32_000), Some(64_000))),
        Some(32_000 - 4_000)
    );
    assert_eq!(
        usable_input_tokens(&capabilities(Some(500_000), Some(500_000))),
        Some(500_000 - 32_768)
    );
    assert_eq!(
        usable_input_tokens(&capabilities(Some(256_000), None)),
        Some(256_000 - 32_000)
    );
    assert_eq!(usable_input_tokens(&Capabilities::default()), None);
}

#[test]
fn the_input_budget_reserves_exactly_the_cap_the_request_sends() {
    for (window, advertised) in [
        (Some(128_000), Some(32_000)),
        (Some(1_048_576), Some(1_048_576)),
        (Some(128_000), Some(256_000)),
        (Some(7), Some(7)),
        (Some(256_000), None),
    ] {
        let capabilities = capabilities(window, advertised);
        let requested =
            crate::request_shape::request_max_output_tokens(&capabilities).map_or(0, |tokens| tokens.get() as usize);
        assert_eq!(
            usable_input_tokens(&capabilities),
            window.map(|window| window as usize - requested),
            "window {window:?} advertised {advertised:?}"
        );
    }
}

#[test]
fn usable_input_tokens_for_generation_subtract_the_generation_budget() {
    assert_eq!(
        usable_input_tokens_for_generation(&capabilities(Some(100), None), 30),
        Some(70)
    );
}

#[test]
fn a_compaction_handoff_must_be_non_empty_and_within_budget() {
    assert!(validate_compaction_handoff("summary", 10).is_ok());
    assert_eq!(
        validate_compaction_handoff("   \n", 10),
        Err(CompactionHandoffError::Empty)
    );
    assert_eq!(
        validate_compaction_handoff("a long summary", 1),
        Err(CompactionHandoffError::TooLarge)
    );
}

#[test]
fn a_provider_prompt_splits_instructions_from_chronological_messages() {
    let prompt = build_provider_prompt(
        &[
            Message::system("stable system prompt"),
            Message::system("stable project context"),
        ],
        &[Message::system("volatile runtime overlay")],
        &[
            Message::user("history user prompt"),
            Message::assistant(Some("history assistant answer".to_owned()), Vec::new()),
        ],
        Message::user("current user prompt"),
        &[Message::assistant(Some("within turn assistant".to_owned()), Vec::new())],
    );

    assert_eq!(prompt.instructions.len(), 3);
    assert_eq!(prompt.messages.len(), 4);
}

use trogonai_harness_types::ToolStatus;
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::id::{ModelId, ToolCallId, ToolName};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::tool_image::ToolImage;
use trogonai_harness_types::{ProviderReplay, UserTurn};

fn fixture_provider(model: &str) -> ProviderSelection {
    ProviderSelection {
        provider: ProviderId::Gateway,
        model: ModelId::new(model).expect("model"),
    }
}

fn measurement_input(with_images: bool) -> ProviderRequestMeasurementInput<'static> {
    ProviderRequestMeasurementInput {
        messages: &[],
        verified_image_count: usize::from(with_images),
    }
}

#[test]
fn provider_request_measurement_detects_images_carried_in_tool_result_memory() {
    let messages = [Message::tool_result(
        ToolCallId::new("call_image").expect("id"),
        ToolName::new("read_image").expect("name"),
        "ok",
        ToolStatus::Success,
    )
    .remembering(ToolResultMemory::inline(2, 2, false).carrying(vec![ToolImage {
        data: "AAAA".to_owned(),
        mime_type: "image/png".to_owned(),
    }]))];
    let measured = measure_provider_request(
        r#"{"prompt":[{"role":"tool","content":"ok"}]}"#,
        ProviderRequestMeasurementInput {
            messages: &messages,
            verified_image_count: 0,
        },
    )
    .expect("measured");
    assert!(measured.image_identity.is_some());
    let text_only = measure_provider_request(
        r#"{"prompt":[{"role":"tool","content":"ok"}]}"#,
        measurement_input(false),
    )
    .expect("text");
    assert!(text_only.image_identity.is_none());
    assert_eq!(text_only.estimated_input_tokens, text_only.text_tokens);
}

fn large_replay_json() -> String {
    format!(
        "[{{\"type\":\"reasoning\",\"text\":\"\",\"providerOptions\":{{\"openai\":{{\"reasoningEncryptedContent\":\"{}\"}}}}}}]",
        "r".repeat(80_000)
    )
}

#[test]
fn provider_request_measurement_includes_serialized_structure() {
    let compact = measure_provider_request(
        r#"{"prompt":[{"role":"user","content":"same"}]}"#,
        measurement_input(false),
    )
    .expect("compact");
    let fragmented = measure_provider_request(
            r#"{"prompt":[{"role":"user","content":"s"},{"role":"user","content":"a"},{"role":"user","content":"m"},{"role":"user","content":"e"}]}"#,
            measurement_input(false),
        )
        .expect("fragmented");
    assert!(fragmented.serialized_bytes > compact.serialized_bytes);
    assert!(fragmented.estimated_input_tokens > compact.estimated_input_tokens);
}

#[test]
fn provider_request_image_accounting_excludes_encoded_payload_length() {
    for (prefix, suffix) in [
        (
            r#"{"input":[{"role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,"#,
            "\"}]}]}",
        ),
        (
            r#"{"prompt":[{"role":"user","content":[{"type":"file","mediaType":"image/png","data":{"type":"data","data":""#,
            "\"}}]}]}",
        ),
    ] {
        let small =
            measure_provider_request(&(prefix.to_owned() + "AAAA" + suffix), measurement_input(true)).expect("small");
        let large = measure_provider_request(
            &(prefix.to_owned() + &"AAAA".repeat(1000) + suffix),
            measurement_input(true),
        )
        .expect("large");
        assert!(large.serialized_bytes > small.serialized_bytes);
        assert_eq!(small.text_tokens, large.text_tokens);
        assert_eq!(small.estimated_input_tokens, large.estimated_input_tokens);
        assert!(small.image_identity.is_some());
        assert_ne!(small.image_identity, large.image_identity);
    }
}

#[test]
fn a_responses_tool_output_image_is_priced_as_image_input_not_text() {
    let body = |payload: &str| {
        format!(
            r#"{{"input":[{{"type":"function_call","call_id":"c1","name":"read_file","arguments":"{{}}"}},{{"type":"function_call_output","call_id":"c1","output":[{{"type":"input_text","text":"capture"}},{{"type":"input_image","image_url":"data:image/png;base64,{payload}"}}]}}]}}"#
        )
    };
    let small = measure_provider_request(&body("AAAA"), measurement_input(true)).expect("small");
    let large = measure_provider_request(&body(&"AAAA".repeat(1000)), measurement_input(true)).expect("large");

    assert!(large.serialized_bytes > small.serialized_bytes);
    assert_eq!(small.text_tokens, large.text_tokens);
    assert_eq!(small.estimated_input_tokens, large.estimated_input_tokens);
    assert!(small.image_identity.is_some());
    assert_ne!(small.image_identity, large.image_identity);
}

#[test]
fn a_chat_completions_image_is_priced_as_image_input_not_text() {
    let body = |url: &str| {
        format!(
            r#"{{"model":"rust/fixture1","messages":[{{"role":"tool","tool_call_id":"r-call","content":"capture"}},{{"role":"user","content":[{{"type":"text","text":"The tool \"read_file\" returned 1 image(s)."}},{{"type":"image_url","image_url":{{"url":"{url}"}}}}]}}]}}"#
        )
    };
    let messages = [Message::tool_result(
        ToolCallId::new("r-call").expect("id"),
        ToolName::new("read_file").expect("name"),
        "capture",
        ToolStatus::Success,
    )
    .remembering(ToolResultMemory::inline(7, 7, false).carrying(vec![ToolImage {
        data: "AAAABBBBCCCCDDDD".to_owned(),
        mime_type: "image/png".to_owned(),
    }]))];

    let measured = measure_provider_request(
        &body("data:image/png;base64,AAAABBBBCCCCDDDD"),
        ProviderRequestMeasurementInput {
            messages: &messages,
            verified_image_count: 0,
        },
    )
    .expect("a chat-completions body is measured");

    assert!(measured.image_identity.is_some());
    assert_eq!(measured.text_tokens, text_tokens(&body("")));
}

#[test]
fn a_request_naming_two_envelopes_cannot_be_measured() {
    let body = r#"{"prompt":[],"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]}"#;

    assert_eq!(
        measure_provider_request(body, measurement_input(true)),
        Err(MeasurementError::Invalid)
    );
}

#[test]
fn an_unknown_request_envelope_falls_back_to_the_text_estimate() {
    let body = r#"{"model":"rust/fixture1","contents":[{"role":"user","parts":[{"inline_data":{"data":"AAAA"}}]}]}"#;

    let cost = measure_provider_request(body, measurement_input(true)).expect("an unknown envelope is still measured");

    assert_eq!(cost.serialized_bytes, body.len());
    assert_eq!(cost.text_tokens, text_tokens(body));
    assert_eq!(cost.estimated_input_tokens, cost.text_tokens);
    assert_eq!(cost.image_identity, None);
}

#[test]
fn provider_request_measurement_learns_the_prior_exact_token_density() {
    let current = RequestCost {
        serialized_bytes: 1_456_988,
        text_tokens: 365_113,
        image_identity: None,
        estimated_input_tokens: 365_113,
    };
    let calibrated = calibrate_provider_request(
        current,
        RequestTokenCalibration {
            request: RequestCost {
                serialized_bytes: 767_736,
                text_tokens: 192_000,
                image_identity: None,
                estimated_input_tokens: 192_000,
            },
            exact_input_tokens: 398_710,
        },
    );
    assert!(calibrated.estimated_input_tokens > 695_142);
    assert!(calibrated.estimated_input_tokens >= current.estimated_input_tokens);
}

#[test]
fn provider_usage_corrects_a_serialized_estimate_downward() {
    let cost = RequestCost {
        serialized_bytes: 34_210,
        text_tokens: 8_892,
        image_identity: None,
        estimated_input_tokens: 8_892,
    };
    let calibrated = calibrate_provider_request(
        cost,
        RequestTokenCalibration {
            request: cost,
            exact_input_tokens: 6_030,
        },
    );
    assert_eq!(calibrated.estimated_input_tokens, 6_030);
    assert_eq!(calibrated.text_tokens, cost.text_tokens);
}

#[test]
fn retained_context_budgets_provider_replay_on_completed_exchanges() {
    let replay = ProviderReplay {
        source: fixture_provider("rust/fixture1"),
        parts_json: large_replay_json(),
    };
    let history = [HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("continue"),
        assistant: String::new(),
        execution: ExecutionMemory {
            tool_steps: vec![
                ToolExecutionStep::default().said("one").replaying(replay.clone()),
                ToolExecutionStep::default().said("two").replaying(replay.clone()),
                ToolExecutionStep::default().said("three").replaying(replay),
            ],
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }))];
    let selected = select_recent_context(&history, 5_990, Some(119_808), Default::default());
    assert_eq!(selected.cut.tool_steps, 2);
    assert!(selected.newest_exchange_tokens >= 20_000);
    let changed_model = select_recent_context(
        &history,
        5_990,
        Some(119_808),
        SelectRecentContextOptions {
            provider: Some(&fixture_provider("fixture/other")),
            reject_oversized_tool_step: false,
        },
    );
    assert_eq!(changed_model.cut.tool_steps, 1);
    assert!(changed_model.newest_exchange_tokens < 100);
}

#[test]
fn retained_context_budgets_replay_on_standalone_assistant_replies() {
    let replay = ProviderReplay {
        source: fixture_provider("rust/fixture1"),
        parts_json: large_replay_json(),
    };
    let turn = AssistantHistoryTurn::new(UserTurn::new("continue"), "small reply").replaying(replay);
    let history = [
        HistoryTurn::Assistant(Box::new(turn.clone())),
        HistoryTurn::Assistant(Box::new(turn.clone())),
        HistoryTurn::Assistant(Box::new(turn)),
    ];
    let selected = select_recent_context(&history, 5_990, Some(119_808), Default::default());
    assert_eq!(selected.cut.turns, 2);
    assert!(selected.newest_exchange_tokens >= 20_000);
}

#[test]
fn provider_request_image_calibration_uses_exact_usage_plus_text_growth() {
    let first = RequestCost {
        serialized_bytes: 4_000_000,
        text_tokens: 100,
        image_identity: Some([1; 32]),
        estimated_input_tokens: 100,
    };
    let mut next = first;
    next.text_tokens = 150;
    next.estimated_input_tokens = 150;
    next.serialized_bytes += 200;
    let calibrated = calibrate_provider_request(
        next,
        RequestTokenCalibration {
            request: first,
            exact_input_tokens: 1000,
        },
    );
    assert_eq!(calibrated.estimated_input_tokens, 1050);
    assert_eq!(calibrated.text_tokens, 150);
}

#[test]
fn compaction_v2_triggers_automatic_work_at_eighty_percent() {
    let capabilities = capabilities(Some(1_000), Some(200));
    let below = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Automatic,
        capabilities: capabilities.clone(),
        request_tokens: 639,
        source_tokens: 640,
        ..CompactionPlanInput::default()
    });
    assert_eq!(below.decision, CompactionDecision::NoOp);

    let at_boundary = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Automatic,
        capabilities: capabilities.clone(),
        request_tokens: 640,
        source_tokens: 640,
        ..CompactionPlanInput::default()
    });
    assert_eq!(at_boundary.decision, CompactionDecision::Compact);
    assert_eq!(at_boundary.usable_input_tokens, Some(800));
    assert_eq!(at_boundary.high_water_tokens, Some(640));
    assert_eq!(at_boundary.session_target_tokens, Some(80));
    assert_eq!(at_boundary.accepted_handoff_tokens, Some(80));
    assert_eq!(at_boundary.generation_tokens, Some(200));

    let protected = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Automatic,
        capabilities: capabilities.clone(),
        request_tokens: 640,
        source_tokens: 640,
        protected_tokens: 20,
        ..CompactionPlanInput::default()
    });
    assert_eq!(protected.accepted_handoff_tokens, Some(80));

    let oversized = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Automatic,
        capabilities,
        request_tokens: 640,
        source_tokens: 640,
        protected_tokens: 200,
        ..CompactionPlanInput::default()
    });
    assert_eq!(oversized.decision, CompactionDecision::NoOp);
}

#[test]
fn retained_context_budgets_preserve_an_oversized_newest_exchange() {
    let caps = capabilities(Some(101_000), Some(1_000));
    assert_eq!(recent_context_target(&caps, 0), 5_000);
    let ordinary = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Automatic,
        capabilities: caps.clone(),
        request_tokens: 80_000,
        source_tokens: 80_000,
        protected_tokens: 12_000,
        newest_exchange_tokens: 4_000,
    });
    assert_eq!(ordinary.accepted_handoff_tokens, Some(10_000));
    let near_ceiling = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Automatic,
        capabilities: caps.clone(),
        request_tokens: 80_000,
        source_tokens: 80_000,
        protected_tokens: 20_000,
        newest_exchange_tokens: 4_000,
    });
    assert_eq!(near_ceiling.accepted_handoff_tokens, Some(5_000));
    let oversized = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Automatic,
        capabilities: caps.clone(),
        request_tokens: 80_000,
        source_tokens: 80_000,
        protected_tokens: 43_000,
        newest_exchange_tokens: 35_000,
    });
    assert_eq!(oversized.accepted_handoff_tokens, Some(10_000));
    let impossible = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Automatic,
        capabilities: caps,
        request_tokens: 110_000,
        source_tokens: 110_000,
        protected_tokens: 100_000,
        newest_exchange_tokens: 90_000,
    });
    assert!(impossible.accepted_handoff_tokens.is_none());
}

#[test]
fn retained_context_selects_whole_parallel_tool_exchanges() {
    let body = "large output ".repeat(2000);
    let calls = [
        ToolCall::local(
            ToolCallId::new("one").expect("id"),
            ToolName::new("read_file").expect("name"),
            "{}".to_owned(),
        ),
        ToolCall::local(
            ToolCallId::new("two").expect("id"),
            ToolName::new("read_file").expect("name"),
            "{}".to_owned(),
        ),
    ];
    let results = [
        PersistedToolResult::new(
            ToolCallId::new("one").expect("id"),
            ToolName::new("read_file").expect("name"),
            PersistedToolStatus::Success,
            body.clone(),
        ),
        PersistedToolResult::new(
            ToolCallId::new("two").expect("id"),
            ToolName::new("read_file").expect("name"),
            PersistedToolStatus::Success,
            body.clone(),
        ),
    ];
    let history = [
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new("old request"),
            "old answer",
        ))),
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
            definition: None,
            user: UserTurn::new("current request"),
            assistant: String::new(),
            execution: ExecutionMemory {
                tool_steps: vec![
                    ToolExecutionStep::default().said("earlier work"),
                    ToolExecutionStep::new(calls.to_vec(), results.to_vec()),
                ],
                ..ExecutionMemory::default()
            },
            provider_replay: None,
        })),
    ];
    let selected = select_recent_context(&history, 5000, None, Default::default());
    assert_eq!(selected.cut.turns, 1);
    assert_eq!(selected.cut.tool_steps, 1);
    assert!(selected.newest_exchange_tokens > 5000);
    let over_capacity = select_recent_context(&history, 5000, Some(10_000), Default::default());
    assert_eq!(over_capacity.cut.turns, 2);
    assert_eq!(over_capacity.cut.tool_steps, 0);
    assert_eq!(over_capacity.estimated_tokens, 0);
}

#[test]
fn manual_compaction_shares_the_budget_and_stops_after_a_smaller_source() {
    let plan = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Manual,
        capabilities: capabilities(Some(1_000), Some(200)),
        request_tokens: 100,
        source_tokens: 400,
        ..CompactionPlanInput::default()
    });
    assert_eq!(plan.decision, CompactionDecision::Compact);
    assert_eq!(plan.accepted_handoff_tokens, Some(80));
    assert_eq!(plan.generation_tokens, Some(200));

    let empty = plan_compaction(CompactionPlanInput {
        trigger: CompactionTrigger::Manual,
        capabilities: capabilities(Some(1_000), None),
        request_tokens: 0,
        source_tokens: 0,
        ..CompactionPlanInput::default()
    });
    assert_eq!(empty.decision, CompactionDecision::NoOp);
}

#[test]
fn malformed_provider_request_measurement_is_rejected() {
    for body in [
        "{",
        r#"{"input":[],"prompt":[]}"#,
        r#"{"input":[{"role":"user","content":[{"type":"input_image"}]}]}"#,
        r#"{"input":[{"role":"user","content":[{"type":"input_image","image_url":"escaped\nimage"}]}]}"#,
        r#"{"prompt":[{"role":"user","content":[{"type":"file","mediaType":"image/png","data":"AAAA"}]}]}"#,
        r#"{"prompt":[{"role":"user","content":[{"type":"file","mediaType":"image/png"}]}]}"#,
        r#"{"prompt":[{"role":"user","content":[{"type":"file","mediaType":"image/png","data":{"type":"url","url":"https://x/y.png"}}]}]}"#,
        r#"{"prompt":[{"role":"user","content":[{"type":"file","mediaType":"image/png","data":{"type":"data"}}]}]}"#,
        r#"{"prompt":[{"role":"user","content":[{"type":"file","mediaType":"image/png","data":{"type":"data","data":"escaped\nimage"}}]}]}"#,
    ] {
        assert_eq!(
            measure_provider_request(body, measurement_input(true)),
            Err(MeasurementError::Invalid)
        );
    }
}

#[test]
fn automatic_compaction_starts_where_the_history_strategy_says() {
    let caps = capabilities(Some(200_000), Some(8_192));
    let usable = usable_input_tokens(&caps).expect("a known window");
    let shed_mark = usable * 4 / 5;
    let reserve_mark = 200_000 - 16_384;
    assert!(
        shed_mark < reserve_mark && reserve_mark < usable,
        "{shed_mark} {reserve_mark} {usable}"
    );
    let at = |tokens: usize, trigger: CompactionTrigger| CompactionPlanInput {
        trigger,
        capabilities: caps.clone(),
        request_tokens: tokens,
        source_tokens: tokens,
        ..CompactionPlanInput::default()
    };
    let decision = |tokens: usize, strategy: HistoryStrategy| {
        plan_compaction_under(at(tokens, CompactionTrigger::Automatic), strategy).decision
    };

    assert_eq!(
        plan_compaction_under(at(shed_mark, CompactionTrigger::Automatic), HistoryStrategy::Shed),
        plan_compaction(at(shed_mark, CompactionTrigger::Automatic)),
        "the default strategy plans what plan_compaction always planned"
    );
    assert_eq!(decision(shed_mark - 1, HistoryStrategy::Shed), CompactionDecision::NoOp);
    assert_eq!(decision(shed_mark, HistoryStrategy::Shed), CompactionDecision::Compact);

    let reserving = HistoryStrategy::ReserveTokens(16_384);
    assert_eq!(reserving.high_water_tokens(&caps), Some(reserve_mark));
    assert_eq!(decision(shed_mark, reserving), CompactionDecision::NoOp);
    assert_eq!(decision(reserve_mark - 1, reserving), CompactionDecision::NoOp);
    assert_eq!(decision(reserve_mark, reserving), CompactionDecision::Compact);

    assert_eq!(HistoryStrategy::Whole.high_water_tokens(&caps), None);
    assert_eq!(decision(usable, HistoryStrategy::Whole), CompactionDecision::NoOp);
    assert_eq!(
        plan_compaction_under(at(usable, CompactionTrigger::Manual), HistoryStrategy::Whole).decision,
        CompactionDecision::Compact,
        "a person asking to compact still can"
    );
}

#[test]
fn a_reserve_larger_than_the_output_cut_still_leaves_room_to_answer() {
    let caps = capabilities(Some(100_000), Some(32_000));
    let usable = usable_input_tokens(&caps).expect("a known window");

    assert_eq!(
        HistoryStrategy::ReserveTokens(1_000).high_water_tokens(&caps),
        Some(usable),
        "a reserve smaller than the output cut does not reach into it"
    );
    assert_eq!(
        HistoryStrategy::ReserveTokens(1_000).high_water_tokens(&Capabilities::default()),
        None
    );
}

#[test]
fn a_turn_opens_on_as_much_history_as_its_strategy_allows() {
    let caps = capabilities(Some(200_000), Some(8_192));

    assert_eq!(
        HistoryStrategy::Shed.opening_budget(&caps),
        HistoryBudget::of_tokens(history_context_budget_tokens(&caps))
    );
    assert_eq!(HistoryStrategy::Whole.opening_budget(&caps), HistoryBudget::UNLIMITED);
    assert_eq!(
        HistoryStrategy::ReserveTokens(16_384).opening_budget(&caps),
        HistoryBudget::of_tokens(200_000 - 16_384)
    );
    assert_eq!(
        HistoryStrategy::ReserveTokens(16_384).opening_budget(&Capabilities::default()),
        HistoryStrategy::Shed.opening_budget(&Capabilities::default()),
        "an unknown window opens like the default"
    );
}

#[test]
fn a_summarizing_strategy_summarizes_once_input_reaches_the_window_less_its_reserve() {
    let caps = capabilities(Some(200_000), Some(8_192));
    let summarizing = HistoryStrategy::Summarize {
        reserve: 16_384,
        keep_recent: 20_000,
    };
    let mark = 200_000 - 16_384;

    assert_eq!(summarizing.summary_threshold(&caps), Some(mark));
    assert!(!summarizing.summarizes_after(&caps, mark - 1), "below the mark");
    assert!(
        !summarizing.summarizes_after(&caps, mark),
        "at the mark Pi does not compact"
    );
    assert!(summarizing.summarizes_after(&caps, mark + 1), "past the mark");
    assert!(summarizing.summarizes_after(&caps, 200_000), "past the mark");
    assert!(
        !summarizing.summarizes_after(&Capabilities::default(), u64::MAX),
        "an unknown window has no mark to reach"
    );
    assert_eq!(
        HistoryStrategy::Summarize {
            reserve: 300_000,
            keep_recent: 20_000,
        }
        .summary_threshold(&caps),
        Some(0),
        "a reserve larger than the window summarizes after every turn"
    );
}

#[test]
fn only_a_summarizing_strategy_ever_summarizes_on_its_own() {
    let caps = capabilities(Some(200_000), Some(8_192));

    for strategy in [
        HistoryStrategy::default(),
        HistoryStrategy::Shed,
        HistoryStrategy::Whole,
        HistoryStrategy::ReserveTokens(16_384),
    ] {
        assert_eq!(strategy.summary_threshold(&caps), None, "{strategy:?}");
        assert!(!strategy.summarizes_after(&caps, u64::MAX), "{strategy:?}");
    }
}

#[test]
fn a_summarizing_strategy_never_sheds_while_it_waits_to_summarize() {
    let caps = capabilities(Some(200_000), Some(8_192));
    let summarizing = HistoryStrategy::Summarize {
        reserve: 16_384,
        keep_recent: 20_000,
    };
    let usable = usable_input_tokens(&caps).expect("a known window");

    assert!(!summarizing.sheds());
    assert_eq!(summarizing.opening_budget(&caps), HistoryBudget::UNLIMITED);
    assert_eq!(
        summarizing.opening_budget(&Capabilities::default()),
        HistoryBudget::UNLIMITED
    );
    assert_eq!(summarizing.high_water_tokens(&caps), None);
    let plan = plan_compaction_under(
        CompactionPlanInput {
            trigger: CompactionTrigger::Automatic,
            capabilities: caps.clone(),
            request_tokens: usable,
            source_tokens: usable,
            ..CompactionPlanInput::default()
        },
        summarizing,
    );
    assert_eq!(
        plan.decision,
        CompactionDecision::NoOp,
        "no automatic shed in the middle of a turn"
    );
}

#[test]
fn pi_and_freehand_history_policies_keep_recent_tokens_and_recover_overflow_by_compacting() {
    let caps = capabilities(Some(32_000), Some(4_096));
    let pi = HistoryStrategy::Summarize {
        reserve: 16_384,
        keep_recent: 20_000,
    };
    let freehand = HistoryStrategy::Fallback {
        reserve: 16_384,
        keep_recent: 20_000,
    };
    let mark = 32_000 - 16_384;

    assert_eq!(pi.keep_recent_tokens(), 20_000);
    assert_eq!(freehand.keep_recent_tokens(), 20_000);
    assert_eq!(HistoryStrategy::Shed.keep_recent_tokens(), 0);
    assert_eq!(HistoryStrategy::Whole.keep_recent_tokens(), 0);
    assert!(pi.compact_before_call());
    assert!(freehand.compact_before_call());
    assert!(!HistoryStrategy::Shed.compact_before_call());
    assert!(!HistoryStrategy::Whole.compact_before_call());
    assert!(pi.recovers_overflow_by_compact());
    assert!(freehand.recovers_overflow_by_compact());
    assert!(!HistoryStrategy::Shed.recovers_overflow_by_compact());
    assert!(!HistoryStrategy::Whole.recovers_overflow_by_compact());
    assert!(!freehand.sheds());
    assert_eq!(freehand.opening_budget(&caps), HistoryBudget::UNLIMITED);
    assert!(!freehand.summarizes_after(&caps, mark));
    assert!(freehand.summarizes_after(&caps, mark + 1));
    assert!(!freehand.summarizes_after(&Capabilities::default(), u64::MAX));
}

#[test]
fn only_fallback_can_trade_output_space_for_input_inside_the_window() {
    let caps = capabilities(Some(32_000), Some(15_616));
    let fallback = HistoryStrategy::Fallback {
        reserve: 16_384,
        keep_recent: 20_000,
    };
    assert_eq!(fallback.reduced_output(&caps, 16_384), None);
    assert_eq!(fallback.reduced_output(&caps, 16_385), Some(15_615));
    assert_eq!(fallback.reduced_output(&caps, 31_999), Some(1));
    assert_eq!(fallback.reduced_output(&caps, 32_000), None);
    assert_eq!(fallback.reduced_output(&caps, usize::MAX), None);
    assert_eq!(fallback.reduced_output(&Capabilities::default(), 24_000), None);
    assert_eq!(fallback.context_after_reply(15_615, "abcd"), 15_616);
    assert_eq!(fallback.context_after_reply(15_615, "abcde"), 15_617);
    for policy in [
        HistoryStrategy::Shed,
        HistoryStrategy::Whole,
        HistoryStrategy::ReserveTokens(100),
        HistoryStrategy::Summarize {
            reserve: 16_384,
            keep_recent: 20_000,
        },
    ] {
        assert_eq!(policy.reduced_output(&caps, 24_000), None);
        assert_eq!(policy.context_after_reply(15_615, "abcde"), 15_615);
    }
}

#[test]
fn history_window_respects_input_capacity_even_when_the_target_is_larger() {
    let turns: Vec<_> = (0..4)
        .map(|_| HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("request"), "answer"))))
        .collect();
    let newest = select_recent_context(&turns, 1, None, Default::default()).estimated_tokens;
    let selected = select_recent_context(&turns, 1_000, Some(2 * newest), Default::default());
    assert_eq!(selected.cut.turns, 3);
    assert_eq!(selected.estimated_tokens, newest);
}

#[test]
fn history_window_accounts_for_runtime_notes_before_keeping_an_exchange() {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("task"), "done");
    turn.execution.context_notes.push(PersistedContextNote {
        after_tool_steps: 0,
        note: ContextNote {
            kind: ContextNoteKind::RuntimeGuidance,
            sources: Vec::new(),
            text: "large ".repeat(500),
        },
    });
    let selected = select_recent_context(
        &[HistoryTurn::Assistant(Box::new(turn))],
        100,
        Some(100),
        Default::default(),
    );
    assert_eq!(selected.cut.turns, 1);
    assert_eq!(selected.estimated_tokens, 0);
}

#[test]
fn omitting_superseded_snapshots_preserves_prompt_and_latest_context() {
    let snapshot = |value: &str| Message::ContextNote {
        note: ContextNote {
            kind: ContextNoteKind::RuntimeContext(trogonai_harness_types::context_note::CapturedRuntimeContext {
                fixed: Vec::new(),
                current: vec![value.to_owned()],
            }),
            sources: Vec::new(),
            text: String::new(),
        },
    };
    let suffix = [snapshot("superseded-snapshot"), snapshot("latest-snapshot")];
    let request = GatewayRequestMessages::project_request(
        &[Message::system("required")],
        &[],
        &[],
        Message::user("current prompt"),
        &suffix,
        true,
    );
    assert_eq!(request.current_user_message_index(), 1);
    let rendered = format!("{:?}", request.messages());
    assert!(rendered.contains("current prompt"));
    assert!(rendered.contains("latest-snapshot"), "{rendered}");
    assert!(!rendered.contains("superseded-snapshot"));
}
