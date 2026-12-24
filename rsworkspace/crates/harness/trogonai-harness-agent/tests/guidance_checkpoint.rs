//! The durable recovery boundary retains consumed guidance.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use async_trait::async_trait;
use futures_executor::block_on;
use std::{cell::RefCell, num::NonZeroU64};
use trogonai_harness_agent::checkpoint::{
    InterruptedTurn, RecoveryAttempts, RecoveryDecision, RecoveryRoute, persist_recovery_checkpoint,
};
use trogonai_harness_agent::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt, QueuedRecovery};
use trogonai_harness_agent::recovery::{FailureCause, Strategy, ToolEvidence};
use trogonai_harness_agent::runtime_config::{GatewayTarget, RuntimeConfig};
use trogonai_harness_agent::runtime_deps::{CheckpointNotKeptError, RecoveryCheckpointStore};
use trogonai_harness_agent::runtime_execution_memory::restored_steering_message;
use trogonai_harness_agent::runtime_execution_memory::{parent_steering_message, steering_message};
use trogonai_harness_agent::turn_opening::{TurnOpening, TurnOpeningRuntime};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_session::{
    DurableBytes, ProviderAttempts, RecoveryCheckpointDisposition, RecoveryToolState, TurnAuthority,
};
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::execution::{PersistedSteering, UserTurn};
use trogonai_harness_types::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{Message, ModelId};
use trogonai_harness_types::{ModelRecoveryAction, ModelRecoveryCause, ProviderId};

#[derive(Default)]
struct Kept(RefCell<Option<RecoveryCheckpoint>>);

#[async_trait(?Send)]
impl RecoveryCheckpointStore for Kept {
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        *self.0.borrow_mut() = Some(checkpoint);
        Ok(())
    }
}

#[derive(Default)]
struct SummaryProvider(std::sync::Mutex<Vec<trogonai_harness_contracts::provider::ProviderRequest>>);
#[async_trait]
impl trogonai_harness_contracts::provider::StreamProvider for SummaryProvider {
    async fn stream(
        &self,
        request: trogonai_harness_contracts::provider::ProviderRequest,
    ) -> Result<trogonai_harness_contracts::provider::EventStream, trogonai_harness_contracts::provider::ProviderError>
    {
        self.0.lock().unwrap().push(request);
        Ok(Box::pin(futures_util::stream::iter(vec![
            Ok(trogonai_harness_contracts::provider::StreamEvent::Content(
                "The original named skill remains active for this turn.".into(),
            )),
            Ok(trogonai_harness_contracts::provider::StreamEvent::Finished(Box::new(
                trogonai_harness_types::ProviderCompletion {
                    content: Some("The original named skill remains active for this turn.".into()),
                    finish_reason: Some(trogonai_harness_types::FinishReason::Stop),
                    ..Default::default()
                },
            ))),
        ])))
    }
    async fn models(&self) -> Result<Vec<ModelId>, trogonai_harness_contracts::provider::ProviderError> {
        Ok(Vec::new())
    }
}

#[test]
fn recovery_checkpoint_retains_long_user_correction_and_parent_provenance() {
    let correction = "請保留完整修正é\n".repeat(300);
    let parent = "parent-agent feedback, not new user authority:\n\ncheck the tests";
    let messages = [
        Message::user(steering_message(&correction)),
        Message::user(parent_steering_message("check the tests")),
    ];
    let store = Kept::default();
    block_on(persist_recovery_checkpoint(
        Some(&store),
        &FixedClock::new(),
        InterruptedTurn {
            turn_id: NonZeroU64::new(7).expect("turn"),
            user: UserTurn::new("original request"),
            current_turn_messages: &messages,
        },
        RecoveryDecision {
            cause: FailureCause::ProviderUnavailable,
            strategy: Some(Strategy::ContinueResponse),
            tool_state: ToolEvidence::None,
            assistant_source: "partial answer".to_owned(),
            route: RecoveryRoute::new(ModelId::new("rust/test1").expect("model"), false, false),
            attempts: RecoveryAttempts::new(3, 1),
        },
        &Tracer::disabled(),
        TraceContext::default(),
    ))
    .expect("durable checkpoint");
    let saved = store.0.borrow();
    let saved = saved.as_ref().expect("saved");
    assert_eq!(
        saved.execution.steering,
        [PersistedSteering::new(correction, 0), PersistedSteering::new(parent, 0)]
    );
    assert_eq!(saved.user.text, "original request");
}

struct Catalog;
impl trogonai_harness_gateway::capabilities::CapabilityResolver for Catalog {
    fn available(&self, model: &ModelId) -> trogonai_harness_gateway::capabilities::Capabilities {
        trogonai_harness_gateway::capabilities::Capabilities::resolve(model.as_str(), None)
    }
    fn resolve(
        &self,
        model: &ModelId,
    ) -> Result<trogonai_harness_gateway::capabilities::Capabilities, trogonai_harness_gateway::capabilities::Cancelled>
    {
        Ok(self.available(model))
    }
}
struct Surface;
#[async_trait(?Send)]
impl trogonai_harness_agent::runtime_deps::SurfaceContext for Surface {
    async fn append_fixed(&self, _: &mut Vec<Message>) {}
    async fn append_current(&self, _: &mut Vec<Message>) {}
}

#[test]
fn resumed_turn_keeps_restored_guidance_when_another_checkpoint_is_built() {
    let model = ModelId::new("rust/test1").expect("model");
    let correction = "請保留完整修正é\n".repeat(300);
    let parent = "parent-agent feedback, not new user authority:\n\ncheck the tests";
    let steering = vec![
        PersistedSteering::new(correction.clone(), 0),
        PersistedSteering::new(parent, 0),
    ];
    let mut job = QueuedPrompt::new(
        "original request",
        PromptRoute {
            model: model.clone(),
            authorization: trogonai_harness_types::gateway::Credential::new("fixture-secret")
                .expect("credential")
                .into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: trogonai_harness_contracts::PermissionMode::Ask,
        },
    );
    job.recovery = Some(QueuedRecovery {
        source_already_presented: false,
        checkpoint: RecoveryCheckpoint {
            disposition: RecoveryCheckpointDisposition::Continuable,
            turn_id: NonZeroU64::new(7).expect("turn"),
            user: UserTurn::new("original request"),
            assistant_source: DurableBytes::new("partial answer"),
            execution: ExecutionMemory {
                context_notes: vec![trogonai_harness_types::context_note::PersistedContextNote {
                    note: trogonai_harness_types::context_note::ContextNote {
                        kind: trogonai_harness_types::context_note::ContextNoteKind::SkillUsed {
                            recovery_text: Some("ORIGINAL_NAMED_SKILL_BODY".into()),
                        },
                        sources: Vec::new(),
                        text: "Named skills used in this turn: build".into(),
                    },
                    after_tool_steps: 0,
                }],
                steering: steering.clone(),
                ..ExecutionMemory::default()
            },
            cause: ModelRecoveryCause::ProviderUnavailable,
            action: ModelRecoveryAction::ContinuingResponse,
            tool_state: RecoveryToolState::None,
            authority: TurnAuthority::new(ProviderId::Gateway, model),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: ProviderAttempts::restored(std::num::NonZeroUsize::new(3).expect("attempts"), 1, false)
                .expect("spent"),
        },
    });
    let mut config = RuntimeConfig::new(
        GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        trogonai_harness_host::CancelToken::new(),
    );
    config.preamble.explicit_skills_section = "REPLACEMENT_NAMED_SKILL_BODY".into();
    let tracer = Tracer::disabled();
    let opening = block_on(TurnOpening::open(
        &TurnOpeningRuntime {
            capabilities: &Catalog,
            surface: &Surface,
            tracer: &tracer,
        },
        &config,
        &job,
        TraceContext::default(),
    ))
    .expect("open restored turn");
    assert!(
        opening
            .within_turn_suffix
            .iter()
            .any(|message| { message.content().is_some_and(|text| text.contains(&correction)) })
    );
    let rebuilt = trogonai_harness_agent::runtime_execution_memory::build_execution_memory(
        &FixedClock::new(),
        &opening.within_turn_suffix,
    )
    .expect("another checkpoint");
    assert_eq!(rebuilt.steering, steering);
    let current = opening.current_user_message.content().unwrap();
    assert_eq!(current.matches("ORIGINAL_NAMED_SKILL_BODY").count(), 1);
    assert!(!current.contains("REPLACEMENT_NAMED_SKILL_BODY"));
    let mut compaction_input = vec![opening.current_user_message.clone()];
    compaction_input.extend(opening.within_turn_suffix.iter().cloned());
    let semantic = trogonai_harness_agent::context_compaction_state::render_semantic_messages(
        &trogonai_harness_agent::context_compaction_state::project_semantic_messages(&compaction_input),
    );
    assert_eq!(semantic.matches("ORIGINAL_NAMED_SKILL_BODY").count(), 1);
    assert!(!semantic.contains("REPLACEMENT_NAMED_SKILL_BODY"));
    let summary_provider = SummaryProvider::default();
    let cancel = trogonai_harness_host::CancelToken::new();
    let clock = FixedClock::new();
    let mut storage = trogonai_harness_agent::context_compaction::ResultStorage::Unavailable;
    let result = block_on(trogonai_harness_agent::context_compaction::compact(
        &summary_provider,
        &compaction_input,
        &mut storage,
        trogonai_harness_agent::context_compaction::ContextCompactionRequest {
            summary_prompt: None,
            cooperative_pulse: None,
            model: ModelId::new("fixture/compactor").unwrap(),
            retry_count: 0,
            cancel: &cancel,
            accepted_tokens: 1024,
            max_output_tokens: Some(256),
            deadline: None,
            compactor_input_tokens: Some(100_000),
            provider_options: Default::default(),
            policy: trogonai_harness_agent::context_compaction::CompactionPolicy::Legacy,
            usage: None,
            trace: TraceContext::default(),
            tracer: &tracer,
            clock: &clock,
            journal: None,
            retained_context: &[],
            observation: None,
            telemetry: None,
            network: None,
            cached_prefix: None,
        },
    ))
    .expect("public recovered-skill compaction");
    assert!(result.handoff.contains("original named skill"));
    let requests = summary_provider.0.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let source = requests[0]
        .messages
        .iter()
        .filter_map(Message::content)
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(source.matches("ORIGINAL_NAMED_SKILL_BODY").count(), 1);
    assert!(!source.contains("REPLACEMENT_NAMED_SKILL_BODY"));

    assert!(
        trogonai_harness_session::durable_execution_json(&rebuilt)
            .to_string()
            .contains("ORIGINAL_NAMED_SKILL_BODY")
    );
    let mut completed = trogonai_harness_types::AssistantHistoryTurn::new(UserTurn::new("original request"), "done");
    completed.execution = rebuilt;
    let stored = trogonai_harness_session::durable_turn_json(&trogonai_harness_types::HistoryTurn::Assistant(
        Box::new(completed),
    ))
    .to_string();
    // A completed turn keeps the body it was sent with, so later requests
    // replay that prompt unchanged.
    assert!(stored.contains("ORIGINAL_NAMED_SKILL_BODY"));
    assert!(!stored.contains("REPLACEMENT_NAMED_SKILL_BODY"));
    assert!(stored.contains("Named skills used in this turn: build"));
}

#[test]
fn a_later_turn_replays_earlier_steering_in_the_envelope_the_model_first_saw() {
    let model = ModelId::new("rust/test1").expect("model");
    let parent = "parent-agent feedback, not new user authority:\n\ncheck the tests";
    let mut earlier = AssistantHistoryTurn::new(UserTurn::new("first request"), "first answer");
    earlier.execution = ExecutionMemory {
        steering: vec![
            PersistedSteering::new("use tabs", 0),
            PersistedSteering::new(parent, 0),
            PersistedSteering::new("", 0),
        ],
        ..ExecutionMemory::default()
    };
    let mut job = QueuedPrompt::new(
        "second request",
        PromptRoute {
            model,
            authorization: trogonai_harness_types::gateway::Credential::new("fixture-secret")
                .expect("credential")
                .into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: trogonai_harness_contracts::PermissionMode::Ask,
        },
    );
    job.history = vec![HistoryTurn::Assistant(Box::new(earlier))];
    let config = RuntimeConfig::new(
        GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        trogonai_harness_host::CancelToken::new(),
    );
    let tracer = Tracer::disabled();
    let opening = block_on(TurnOpening::open(
        &TurnOpeningRuntime {
            capabilities: &Catalog,
            surface: &Surface,
            tracer: &tracer,
        },
        &config,
        &job,
        TraceContext::default(),
    ))
    .expect("open later turn");
    let contents: Vec<&str> = opening.history_messages.iter().filter_map(Message::content).collect();
    let tabs = steering_message("use tabs");
    let check = parent_steering_message("check the tests");
    assert!(contents.contains(&tabs.as_str()), "{contents:?}");
    assert!(contents.contains(&check.as_str()), "{contents:?}");
    assert_eq!(
        contents.iter().filter(|text| text.contains("steering>")).count(),
        2,
        "{contents:?}"
    );
}

#[test]
fn steering_text_already_in_an_envelope_is_not_wrapped_twice() {
    let user = steering_message("use tabs");
    let parent = parent_steering_message("check the tests");
    for enveloped in [user, parent] {
        let restored = restored_steering_message(&PersistedSteering::new(enveloped.clone(), 0));
        assert_eq!(restored.content(), Some(enveloped.as_str()));
    }
}
