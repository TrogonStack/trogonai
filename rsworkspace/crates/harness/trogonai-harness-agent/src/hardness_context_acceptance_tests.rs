use super::*;

use std::num::NonZeroU32;

use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_text::StreamingEstimator;
use trogonai_harness_types::ToolCall;

use crate::context_compaction::{ContextCompactionError, ResultStorage};
use crate::context_compaction_plan::CompactionContinuation;
use crate::context_compaction_transaction::{
    ContextCompactionTransactionError, ContextCompactionTransactionRequest, compact_context_transaction,
};
use crate::prompt_context::{CompactionTrigger, ProviderRequestMeasurementInput, measure_provider_request};

const FIRST_MARKER: &str = "FIRST_FILE_BODY_IS_COUNTED_ONCE";
const SECOND_MARKER: &str = "SECOND_FILE_BODY_IS_COUNTED_ONCE";
const FINAL: &str = "Both files were read and the task is complete.";

fn read_call(id: &str, path: &str) -> ToolCall {
    ToolCall::local(
        trogonai_harness_types::ToolCallId::new(id).unwrap(),
        ToolName::new("read_file").unwrap(),
        serde_json::json!({"path":path}).to_string(),
    )
}

fn reads_then_finishes() -> Arc<Answering> {
    let mut first = answering(None, FinishReason::ToolCalls);
    first.tool_calls = vec![read_call("read-first", "pkg/first.txt")];
    let mut second = answering(None, FinishReason::ToolCalls);
    second.tool_calls = vec![read_call("read-second", "pkg/second.txt")];
    Answering::with(vec![first, second, answering(Some(FINAL), FinishReason::Stop)])
}

fn run_reads(capabilities: Option<Capabilities>, attempts: u32, first: &str, second: &str) -> Vec<ProviderRequest> {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    rig.catalog.capabilities = capabilities;
    let mut config = a_config();
    config.gateway.max_provider_attempts = attempts;
    let mut job = a_named_job();
    job.prompt = "Read both files and finish the task.".to_owned();
    job.permission.mode = trogonai_harness_contracts::PermissionMode::Yolo;
    let files = MemoryFileSystem::new()
        .with_file("/w/pkg/first.txt", first)
        .with_file("/w/pkg/second.txt", second);
    rig.registry = trogonai_harness_tooling::Registry::new();
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut rig.registry,
            &["read_file"],
            std::path::Path::new("/w"),
            Arc::new(files.clone()),
            Arc::new(files.clone()),
        ),
        "read_file is a component; run mise run harness:components"
    );
    let provider = reads_then_finishes();
    let committed = file_task_acceptance_tests::run_admitted_file_task(
        &rig,
        &config,
        &job,
        &files,
        provider.clone(),
        file_task_acceptance_tests::FileTaskPolicy {
            host: memory_host(files.clone()),
            directories: Arc::new(files.clone()),
            rules: PermissionRuleSet::new(vec![trogonai_harness_permissions::rule::PermissionRule::new(
                "*",
                "pkg/**",
                trogonai_harness_contracts::PermissionAction::Allow,
            )]),
            grants: SessionGrants::new(),
        },
    );
    assert_eq!(committed, 0);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains(FINAL));
    provider.requests()
}

fn estimate(text: &str) -> usize {
    let mut counter = StreamingEstimator::new();
    counter.consume(text);
    counter.estimate().value() as usize
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn actual_file_reads_fit_the_once_serialized_context_budget() {
    let first = format!("{FIRST_MARKER}\n{}", "alpha bravo charlie delta\n".repeat(120));
    let second = format!("{SECOND_MARKER}\n{}", "echo foxtrot golf hotel\n".repeat(120));
    let baseline = run_reads(None, 3, &first, &second);
    assert_eq!(baseline.len(), 3);
    let bodies: Vec<_> = baseline
        .iter()
        .map(|request| trogonai_harness_gateway::request_body(request).unwrap())
        .collect();
    assert_eq!(bodies[0].matches(FIRST_MARKER).count(), 0);
    assert_eq!(bodies[1].matches(FIRST_MARKER).count(), 1);
    assert_eq!(bodies[2].matches(FIRST_MARKER).count(), 1);
    assert_eq!(bodies[2].matches(SECOND_MARKER).count(), 1);
    let once = bodies.iter().map(|body| estimate(body)).max().unwrap();
    let usable = once + once / 3 + 128;
    assert!(once + estimate(&first) + estimate(&second) > usable);
    let model = Capabilities::for_model(a_model().as_str());
    let caps = model.clone().merge(Some(&trogonai_harness_gateway::GatewayMetadata {
        reasoning: model.reasoning().clone(),
        features: model.features(),
        context_window: NonZeroU32::new((usable + 1024).try_into().unwrap()),
        max_output_tokens: NonZeroU32::new(1024),
    }));
    let bounded = run_reads(Some(caps), 3, &first, &second);
    assert_eq!(bounded.len(), 3, "no phantom overflow or compaction call");
    for request in &bounded {
        let body = trogonai_harness_gateway::request_body(request).unwrap();
        let cost = measure_provider_request(
            &body,
            ProviderRequestMeasurementInput {
                messages: &request.messages,
                verified_image_count: 0,
            },
        )
        .unwrap();
        assert_eq!(cost.estimated_input_tokens, estimate(&body));
        assert!(cost.estimated_input_tokens < usable);
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn one_provider_attempt_does_not_spend_successful_tool_step_capacity() {
    let requests = run_reads(
        Some(Capabilities::for_model(a_model().as_str())),
        1,
        FIRST_MARKER,
        SECOND_MARKER,
    );
    assert_eq!(requests.len(), 3);
    let body = trogonai_harness_gateway::request_body(&requests[2]).unwrap();
    assert_eq!(body.matches(FIRST_MARKER).count(), 1);
    assert_eq!(body.matches(SECOND_MARKER).count(), 1);
}

#[test]
fn empty_or_invalid_compaction_cannot_publish_over_the_original_context() {
    for (replies, expected_error, expected_calls) in [
        (
            vec![
                answering(Some(""), FinishReason::Stop),
                answering(Some(""), FinishReason::Stop),
            ],
            Some(ContextCompactionError::InvalidCompactionHandoff),
            2,
        ),
        (
            vec![
                answering(Some(" \n\t"), FinishReason::Stop),
                answering(Some("\t "), FinishReason::Stop),
            ],
            Some(ContextCompactionError::InvalidCompactionHandoff),
            2,
        ),
        (
            vec![answering(Some("partial"), FinishReason::Length)],
            Some(ContextCompactionError::IncompleteCompactionHandoff),
            1,
        ),
        (
            {
                let mut call = answering(None, FinishReason::Stop);
                call.tool_calls = vec![read_call("unexpected", "pkg/first.txt")];
                vec![call]
            },
            Some(ContextCompactionError::CompactionToolCallRejected),
            1,
        ),
        (
            vec![
                answering(Some(""), FinishReason::Stop),
                answering(
                    Some("The original task and completed evidence remain available."),
                    FinishReason::Stop,
                ),
            ],
            None,
            2,
        ),
    ] {
        let provider = Answering::with(replies);
        let mut source = vec![
            Message::user("Preserve the original task."),
            Message::assistant(Some("Completed evidence.".to_owned()), Vec::new()),
        ];
        let before = source.clone();
        let committed = Mutex::new(Vec::new());
        let publish = |turn| {
            committed.lock().unwrap().push(turn);
            Ok(())
        };
        let clock = FixedClock::new();
        let cancel = trogonai_harness_host::CancelToken::new();
        let tracer = Tracer::disabled();
        let caps = Capabilities::for_model(a_model().as_str()).with_context_window(NonZeroU32::new(100_000));
        let result = futures_executor::block_on(compact_context_transaction(
            provider.as_ref(),
            ContextCompactionTransactionRequest {
                trigger: CompactionTrigger::Manual,
                operation_id: None,
                activity_origin: None,
                failure_provenance: None,
                provider: trogonai_harness_types::ProviderId::Gateway,
                working_capabilities: caps.clone(),
                request_tokens: 10_000,
                source_tokens: 5_000,
                continuation: CompactionContinuation {
                    instructions: vec![Message::system("Trusted instructions stay fixed.")],
                    messages: vec![
                        Message::user("handoff"),
                        Message::user("Keep the newest user instruction."),
                    ],
                    handoff_message_index: 0,
                    model: a_model().as_str().to_owned(),
                    provider_options: Default::default(),
                    max_output_tokens: Some(1024),
                },
                active_prefix: None,
                retained_from: None,
                newest_exchange_tokens: 20,
                source_messages: &mut source,
                source_opening: trogonai_harness_types::CompactionSourceOpening::Conversation,
                uncertain_source_message_count: 0,
                result_storage: ResultStorage::Unavailable,
                compaction_model: a_model().as_str().to_owned(),
                compactor_capabilities: caps,
                commit_effect: None,
                propagate_history: Some(&publish),
                activity: None,
                cancel: &cancel,
                trace: Default::default(),
                tracer: &tracer,
                clock: &clock,
                journal: None,
                observation: None,
                retry_count: 1,
                removed_turn_count: 1,
                compaction_count: 1,
                measure_body: Arc::new(|instructions, messages| {
                    let mut combined = instructions.to_vec();
                    combined.extend_from_slice(messages);
                    trogonai_harness_gateway::request_body(&ProviderRequest {
                        model: a_model(),
                        messages: combined,
                        tools: Vec::new(),
                        selected_dynamic: Vec::new(),
                        tool_choice: trogonai_harness_contracts::ToolChoice::None,
                        options: Default::default(),
                        images: Default::default(),
                    })
                    .ok()
                }),
            },
        ));
        assert_eq!(source, before);
        assert_eq!(provider.requests().len(), expected_calls);
        if let Some(error) = expected_error {
            assert_eq!(result, Err(ContextCompactionTransactionError::Compaction(error)));
            assert!(committed.lock().unwrap().is_empty());
        } else {
            assert!(result.unwrap().is_some());
            assert_eq!(committed.lock().unwrap().len(), 1);
        }
    }
}
