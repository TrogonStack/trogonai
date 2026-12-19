use super::*;
use crate::step_dispatch::SerialCallSurfaces;
use crate::tool_preparation::{NoClassification, PreparationConfig};
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use trogonai_harness_contracts::{ToolContext, permission::PermissionMode};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::{command_effect::TargetOs, mutation::FileTargetPreparer, target::WorkspaceTargets};
use trogonai_harness_session::{
    DurableBytes, ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState, TurnAuthority,
};
use trogonai_harness_tooling::{
    call_target::{CallJudgement, NoDynamicTools},
    run_command::CommandHost,
};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

pub(super) struct Scripted {
    steps: Mutex<VecDeque<Vec<StreamEvent>>>,
    pub(super) requests: Mutex<Vec<ProviderRequest>>,
    cancel: Option<trogonai_harness_host::CancelToken>,
}

impl Scripted {
    pub(super) fn new(steps: Vec<Vec<StreamEvent>>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into()),
            requests: Mutex::default(),
            cancel: None,
        })
    }
}

#[async_trait]
impl StreamProvider for Scripted {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        let events = self.steps.lock().unwrap().pop_front().expect("scripted step");
        Ok(Box::pin(futures_util::stream::iter(events.into_iter().map(Ok))))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

pub(super) fn stopped(content: Option<&str>) -> StreamEvent {
    StreamEvent::Finished(Box::new(answering(content, FinishReason::Stop)))
}

fn assert_empty_turn_fails(content: Option<&str>, mut events: Vec<StreamEvent>) {
    events.push(stopped(content));
    let provider = Scripted::new(vec![events, vec![stopped(Some("unrequested retry"))]]);
    let rig = Rig::new();
    let job = a_named_job();
    rig.run(&a_config(), &job, &Serving(provider.clone())).unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(rig.traced().contains("outcome_kind=empty_response"));
    assert!(!rig.said.operational().iter().any(|line| line.trim() == "Done."));
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .expect("failure notice survives durable history");
    assert_eq!(restored.user().unwrap().text, job.prompt);
    let notice = restored.assistant_text().expect("durable failure notice");
    assert!(notice.contains("no answer") && notice.contains("retry"), "{notice}");
    assert!(rig.said.operational().iter().any(|line| line.trim() == notice));
    let HistoryTurn::Assistant(answer) = restored else {
        panic!("durable terminal record")
    };
    assert!(answer.execution.tool_steps.is_empty());
    assert!(answer.provider_replay.is_none());
}

#[test]
fn no_terminal_content_fails_without_retrying() {
    assert_empty_turn_fails(None, Vec::new());
}

#[test]
fn empty_terminal_content_fails_without_retrying() {
    assert_empty_turn_fails(Some(""), Vec::new());
}

#[test]
fn ascii_whitespace_terminal_content_fails_without_retrying() {
    assert_empty_turn_fails(Some(" \n\t\r"), Vec::new());
}

#[test]
fn unicode_whitespace_terminal_content_fails_without_retrying() {
    assert_empty_turn_fails(Some("\u{a0}\u{2003}\u{2028}\u{3000}"), Vec::new());
}

#[test]
fn streamed_whitespace_fails_without_retrying() {
    assert_empty_turn_fails(None, vec![StreamEvent::Content(" \n\u{2003}".into())]);
}

#[test]
fn reasoning_without_an_answer_fails_without_retrying() {
    assert_empty_turn_fails(None, vec![StreamEvent::Reasoning("considering the request".into())]);
}

fn durable(rig: &Rig) -> trogonai_harness_types::history::AssistantHistoryTurn {
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .expect("terminal history survives encoding");
    let HistoryTurn::Assistant(answer) = restored else {
        panic!("assistant terminal record")
    };
    *answer
}

#[test]
fn visible_streamed_and_final_only_answers_keep_their_existing_precedence() {
    for (streamed, terminal, expected) in [
        (None, Some("final-only answer"), "final-only answer"),
        (Some("streamed answer"), Some(" \n\t"), "streamed answer"),
        (Some("streamed answer"), Some("other final answer"), "streamed answer"),
        (Some("streamed answer"), None, "streamed answer"),
    ] {
        let mut events = Vec::new();
        if let Some(text) = streamed {
            events.push(StreamEvent::Content(text.into()));
        }
        events.push(stopped(terminal));
        let provider = Scripted::new(vec![events]);
        let rig = Rig::new();
        rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
            .unwrap();
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
        assert_eq!(durable(&rig).assistant, expected);
        assert!(!rig.traced().contains("outcome_kind=empty_response"));
    }
}

fn call() -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new("t-read").unwrap(),
        ToolName::new("read_file").unwrap(),
        r#"{"path":"evidence.txt"}"#.into(),
    )
}

fn execution(memory: trogonai_harness_types::ToolResultMemory) -> trogonai_harness_types::ExecutionMemory {
    let call = call();
    trogonai_harness_types::ExecutionMemory {
        tool_steps: vec![trogonai_harness_types::ToolExecutionStep::new(
            vec![call.clone()],
            vec![
                trogonai_harness_types::PersistedToolResult::new(
                    call.id,
                    call.name,
                    trogonai_harness_types::PersistedToolStatus::Success,
                    "",
                )
                .remembering(memory),
            ],
        )],
        ..Default::default()
    }
}

fn recovering_job(source: &str, execution: trogonai_harness_types::ExecutionMemory) -> QueuedPrompt {
    let mut job = a_named_job();
    job.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint: RecoveryCheckpoint {
            disposition: RecoveryCheckpointDisposition::Continuable,
            turn_id: NonZeroU64::new(job.turn_id.get()).unwrap(),
            user: trogonai_harness_types::UserTurn::new(job.prompt.clone()),
            assistant_source: DurableBytes::new(source.as_bytes().to_vec()),
            execution,
            cause: trogonai_harness_types::recovery::ModelRecoveryCause::NetworkInterrupted,
            action: trogonai_harness_types::recovery::ModelRecoveryAction::Paused,
            tool_state: RecoveryToolState::default(),
            authority: TurnAuthority::new(job.provider, job.route.model.clone()),
            requested_fast_mode: false,
            fast_mode: false,
            attempts: ProviderAttempts::new(NonZeroUsize::new(3).unwrap()),
        },
        source_already_presented: false,
    });
    job
}

#[test]
fn prior_session_answers_and_tool_work_do_not_exempt_a_fresh_empty_turn() {
    let mut job = a_named_job();
    let mut prior = trogonai_harness_types::history::AssistantHistoryTurn::new(
        trogonai_harness_types::UserTurn::new("prior request"),
        "prior answer",
    );
    prior.execution = execution(trogonai_harness_types::ToolResultMemory::inline(0, 0, false));
    job.history.push(HistoryTurn::Assistant(Box::new(prior)));
    let provider = Scripted::new(vec![vec![stopped(None)]]);
    let rig = Rig::new();
    rig.run(&a_config(), &job, &Serving(provider.clone())).unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(rig.traced().contains("outcome_kind=empty_response"));
    assert!(durable(&rig).execution.tool_steps.is_empty());
}

#[test]
fn retained_stop_answers_are_not_reclassified_as_empty() {
    let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks
        .register_stop(Insists::saying(StopAction::ContinueOnce {
            context: "check again".into(),
        }))
        .unwrap();
    let rig = Rig::hooked(hooks.freeze());
    let provider = Scripted::new(vec![vec![stopped(Some("retained answer"))], vec![stopped(None)]]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(durable(&rig).assistant.contains("retained answer"));
    assert!(!rig.traced().contains("outcome_kind=empty_response"));
}

fn delivering_job(source: &str) -> QueuedPrompt {
    let mut job = recovering_job(source, Default::default());
    job.recovery.as_mut().unwrap().checkpoint.action =
        trogonai_harness_types::recovery::ModelRecoveryAction::DeliveringResponse;
    job
}

#[test]
fn a_saved_final_reply_is_delivered_once_without_asking_the_model() {
    let job = delivering_job("saved final reply");
    let rig = Rig::new();
    let provider = Scripted::new(vec![vec![stopped(Some("a different reply"))]]);
    rig.run(&a_config(), &job, &Serving(provider.clone())).unwrap();
    assert!(provider.requests.lock().unwrap().is_empty());
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(durable(&rig).assistant, "saved final reply");
}

#[test]
fn a_saved_final_reply_gives_way_to_a_stop_hook_that_has_not_run() {
    let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks.register_stop(Insists::saying(StopAction::Allow)).unwrap();
    let rig = Rig::hooked(hooks.freeze());
    let job = delivering_job("saved final reply");
    let provider = Scripted::new(vec![vec![stopped(Some("asked again"))]]);
    rig.run(&a_config(), &job, &Serving(provider.clone())).unwrap();
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        1,
        "the unrun stop hook was skipped by delivering the saved reply"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn resumed_answer_source_is_not_reclassified_as_empty() {
    let job = recovering_job("resumed answer", Default::default());
    let rig = Rig::new();
    let provider = Scripted::new(vec![vec![stopped(None)]]);
    rig.run(&a_config(), &job, &Serving(provider.clone())).unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(durable(&rig).assistant.contains("resumed answer"));
    assert!(!rig.traced().contains("outcome_kind=empty_response"));
}

#[test]
fn resumed_saved_images_remain_work_without_plain_text() {
    let image = trogonai_harness_types::ToolImage {
        data: "aW1hZ2U=".into(),
        mime_type: "image/png".into(),
    };
    let memory = trogonai_harness_types::ToolResultMemory::inline(0, 0, false)
        .carrying(vec![image.clone()])
        .saving_images("saved-image");
    let job = recovering_job("", execution(memory.clone()));
    let provider = Scripted::new(vec![vec![stopped(None)], vec![stopped(None)]]);
    let mut rig = Rig::new();
    let mut metadata = trogonai_harness_gateway::capabilities::GatewayMetadata::default();
    metadata.features.vision = true;
    metadata.features.file_input = true;
    rig.catalog.capabilities = Some(Capabilities::resolve(job.route.model.as_str(), Some(&metadata)));
    rig.run(&a_config(), &job, &Serving(provider.clone())).unwrap();
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        2,
        "asked once what it did, then left to end"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let answer = durable(&rig);
    assert_eq!(answer.execution.tool_steps.len(), 1);
    let results = &answer.execution.tool_steps[0].tool_results;
    assert_eq!(results.len(), 1);
    assert!(results[0].output.is_empty());
    assert_eq!(results[0].memory.image_handle(), Some("saved-image"));
    let requests = provider.requests.lock().unwrap();
    assert!(requests[0].messages.iter().any(|message| matches!(message,
        Message::ToolResult {memory: Some(memory), ..} if memory.images() == [image.clone()]
    )));
    assert!(!rig.traced().contains("outcome_kind=empty_response"));
}

#[test]
fn resumed_fragment_work_is_not_reclassified_as_an_empty_turn() {
    let memory = trogonai_harness_types::ToolResultMemory::inline(0, 0, false).carrying_output_fragments(vec![
        trogonai_harness_types::ToolOutputFragment::Json(
            trogonai_harness_types::ToolStructuredContent::parse(r#"{"verified":true}"#).unwrap(),
        ),
    ]);
    let job = recovering_job("", execution(memory.clone()));
    let provider = Scripted::new(vec![vec![stopped(None)], vec![stopped(None)]]);
    let rig = Rig::new();
    rig.run(&a_config(), &job, &Serving(provider.clone())).unwrap();
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        2,
        "asked once what it did, then left to end"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let requests = provider.requests.lock().unwrap();
    assert!(requests[0].messages.iter().any(|message| matches!(
        message, Message::ToolResult {memory: Some(presented), ..}
        if presented.output_fragments() == memory.output_fragments()
    )));
    assert_eq!(durable(&rig).execution.tool_steps[0].tool_results.len(), 1);
    assert!(!rig.traced().contains("outcome_kind=empty_response"));
}

#[test]
fn provider_executed_tool_work_can_complete_without_prose() {
    let provider = Scripted::new(vec![
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![trogonai_harness_types::ToolCall::provider_executed(
                trogonai_harness_types::ToolCallId::new("provider-work").unwrap(),
                ToolName::new("read_file").unwrap(),
                "{}".into(),
                "verified evidence".into(),
            )],
            ..answering(None, FinishReason::ToolCalls)
        }))],
        vec![stopped(None)],
        vec![stopped(None)],
    ]);
    let rig = Rig::new();
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        3,
        "asked once what it did, then left to end"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let answer = durable(&rig);
    assert_eq!(answer.execution.tool_steps.len(), 1);
    assert_eq!(answer.execution.tool_steps[0].tool_calls.len(), 1);
    assert_eq!(
        answer.execution.tool_steps[0].tool_calls[0].provider_result(),
        Some("verified evidence")
    );
    let results = &answer.execution.tool_steps[0].tool_results;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].output, "verified evidence");
}

#[test]
fn a_cancelled_completion_does_not_become_an_empty_response_failure() {
    let config = a_config();
    let mut provider = Scripted::new(vec![vec![stopped(None)]]);
    Arc::get_mut(&mut provider).unwrap().cancel = Some(config.cancel.clone());
    let rig = Rig::new();
    rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Interrupted]);
    assert!(!rig.traced().contains("outcome_kind=empty_response"));
}

#[test]
fn an_unfinished_stream_keeps_its_recovery_outcome() {
    let mut config = a_config();
    config.gateway.max_provider_attempts = 1;
    let provider = Scripted::new(vec![vec![StreamEvent::Content("partial answer".into())]]);
    let rig = Rig::new();
    rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(!rig.traced().contains("outcome_kind=empty_response"));
}

pub(super) struct RegisteredExecutor<'a>(pub(super) crate::tool_runtime::ToolMachine<'a>);

#[async_trait(?Send)]
impl crate::runtime_deps::ToolExecutor for RegisteredExecutor<'_> {
    async fn execute(
        &self,
        request: crate::tool_contracts::ToolExecutionRequest<'_>,
    ) -> Result<crate::tool_contracts::ToolExecutionResult, crate::parallel_execution::ToolRunError> {
        crate::turn_execution::tests::execute_as_its_own_call(&self.0, request).await
    }

    fn format_error(&self, _name: &ToolName, error: &crate::parallel_execution::ToolRunError) -> String {
        error.label().into()
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_real_local_read_can_complete_without_assistant_prose() {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    let mut job = a_named_job();
    job.permission.mode = PermissionMode::Yolo;
    let config = a_config();
    let files = MemoryFileSystem::new().with_file("/w/evidence.txt", "verified local evidence\n");
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(&files, "/w");
    let context = ToolContext {
        cancel: config.cancel.clone(),
        trace_parent: None,
        host: memory_host(files.clone()),
        session_id: trogonai_harness_types::SessionId::new("empty-turn-control").unwrap(),
        call_id: trogonai_harness_types::ToolCallId::new("initial").unwrap(),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let resolver = PathResolver::new(Arc::new(files.clone()));
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files.clone())));
    let root = WorkspaceRoot::new("/w").unwrap();
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::Linux,
        login_shell: Some(Path::new("/bin/sh")),
    };
    let judgement = CallJudgement {
        registry: &rig.registry,
        targets: &targets,
        context: &context,
        command: &command,
        dynamic: &NoDynamicTools,
    };
    let mutations = FileTargetPreparer::new(Arc::new(files));
    let preparation = PreparationConfig {
        judgement: &judgement,
        mutations: &mutations,
        advertised_dynamic: &[],
        cancel: &config.cancel,
        classifiers: &NoClassification,
    };
    let dispatcher =
        trogonai_harness_tooling::Dispatcher::new(rig.registry.clone(), Arc::new(trogonai_harness_contracts::AllowAll));
    let executor = RegisteredExecutor(crate::tool_runtime::ToolMachine {
        dispatcher: &dispatcher,
        context: &context,
        clock: &rig.clock,
        dynamic_tools: None,
        admission: None,
        directory: None,
        approver: None,
        mutations: None,
        journal: None,
        script_replay: None,
        turn_source: trogonai_harness_types::TurnSource::Process,
        subagent: None,
    });
    let provider = Scripted::new(vec![
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![call()],
            ..answering(None, FinishReason::ToolCalls)
        }))],
        vec![stopped(None)],
        vec![stopped(None)],
    ]);
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |baseline| {
        let tools = ToolDispatchSeams {
            preparation: &preparation,
            executor: &executor,
            surfaces: SerialCallSurfaces { ..baseline.surfaces },
            ..*baseline
        };
        rig.run_with_tools(
            &config,
            &job,
            &Serving(provider.clone()),
            &VerifiedAttachments::none(),
            Some(&tools),
        )
        .unwrap();
    });
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        3,
        "asked once what it did, then left to end"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let answer = durable(&rig);
    assert_eq!(answer.execution.tool_steps.len(), 1);
    assert_eq!(answer.execution.tool_steps[0].tool_calls, [call()]);
    let results = &answer.execution.tool_steps[0].tool_results;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, trogonai_harness_types::PersistedToolStatus::Success);
    assert!(results[0].output.contains("verified local evidence"));
    let requests = provider.requests.lock().unwrap();
    assert!(requests[1].messages.iter().any(|message| matches!(
        message, Message::ToolResult {tool_call_id, content, status: trogonai_harness_types::ToolStatus::Success, ..}
        if tool_call_id == &call().id && content.contains("verified local evidence")
    )));
}

#[test]
fn an_empty_stop_cannot_offer_fabricated_success_to_a_continuation_hook() {
    let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks
        .register_stop(Insists::saying(StopAction::ContinueOnce {
            context: "check again".into(),
        }))
        .unwrap();
    let rig = Rig::hooked(hooks.freeze());
    let provider = Scripted::new(vec![vec![stopped(None)], vec![stopped(Some("unrequested retry"))]]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(rig.traced().contains("outcome_kind=empty_response"));
}
