use super::*;

use std::path::{Path, PathBuf};

use trogonai_harness_contracts::{PermissionMode, Tool, ToolContext, ToolError, ToolOutcome, ToolSpec};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::{command_effect::TargetOs, mutation::FileTargetPreparer, target::WorkspaceTargets};
use trogonai_harness_tooling::{
    call_target::{CallJudgement, NoDynamicTools},
    run_command::CommandHost,
};
use trogonai_harness_types::{
    PersistedToolResult, PersistedToolStatus, ReadCoverage, ToolOutputFragment, ToolResultMemory, ToolStructuredContent,
};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

use super::loop_recovery_acceptance_tests::{ScriptedRecovery, StoredTurn, fault, run_recording_with_tools, terminal};
use crate::parallel_execution::ToolRunError;
use crate::runtime_deps::ToolExecutor;
use crate::step_dispatch::SerialCallSurfaces;
use crate::tool_contracts::{ToolExecutionRequest, ToolExecutionResult};
use crate::tool_preparation::{NoClassification, PreparationConfig};
use crate::tool_runtime::ToolMachine;
use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_contracts::provider::NetworkFailureCause;
use trogonai_harness_session::{
    DurableBytes, ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState, TurnAuthority,
};
use trogonai_harness_types::{
    CommittedFileContent, CommittedFileKind, CommittedFileLine, CommittedFilePresentation, DiffStat, ToolExecutionStep,
    ToolImage, ToolLifecycleId,
};

const SOURCE: &str = "/w/evidence.txt";
const RECEIPT: &str = "/w/receipt.txt";
const INPUT: &str = "verified local evidence\n";
const PROVIDER_OUTPUT: &str = "verified provider evidence";
const FINAL: &str = "Verified rich evidence.";

fn fragments() -> Vec<ToolOutputFragment> {
    vec![
        ToolOutputFragment::Json(
            ToolStructuredContent::parse(r#"{"verified":true,"nested":{"api_key":"fixture-value"}}"#).unwrap(),
        ),
        ToolOutputFragment::LinkedResource(
            trogonai_harness_types::ToolLinkedResource::new(
                "resource://evidence/verified",
                Some("application/json".into()),
                Some("verbatim resource projection\n\t".into()),
            )
            .unwrap(),
        ),
    ]
}

fn local_call() -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new("local-rich").unwrap(),
        ToolName::new("gather_evidence").unwrap(),
        r#"{"path":"evidence.txt","provider_native":true}"#.into(),
    )
}

fn provider_call() -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::provider_executed(
        trogonai_harness_types::ToolCallId::new("provider-rich").unwrap(),
        ToolName::new("gather_evidence").unwrap(),
        "{}".into(),
        PROVIDER_OUTPUT.into(),
    )
}

struct GatherEvidence {
    spec: ToolSpec,
    calls: Arc<Mutex<Vec<trogonai_harness_types::ToolCallId>>>,
}

#[async_trait(?Send)]
impl Tool for GatherEvidence {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.calls.lock().unwrap().push(context.call_id.clone());
        // The file read is the host's, shown whole: what this test checks is
        // how the rich result carries it, not how a read tool reads.
        let _ = arguments;
        let bytes = context
            .host
            .files()
            .read(Path::new(SOURCE))
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        let read = ToolOutcome::text(String::from_utf8_lossy(&bytes).into_owned())
            .covering(ReadCoverage::FileShown)
            .reading(trogonai_harness_contracts::FileRead {
                path: PathBuf::from(SOURCE),
                modified: None,
                content_hash: trogonai_harness_types::ContentHash::of(&bytes),
            });
        context
            .host
            .files()
            .write(Path::new(RECEIPT), b"evidence gathered\n")
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        Ok(read
            .with_output_fragments(fragments())
            .touching(RECEIPT)
            .reporting_usage(trogonai_harness_types::ToolUsage {
                input_tokens: 7,
                output_tokens: 3,
                web_search_requests: 1,
            }))
    }
}

struct RichProvider {
    clock: trogonai_harness_host::memory::FixedClock,
    requests: Mutex<Vec<ProviderRequest>>,
    received: Mutex<Option<ToolResultMemory>>,
}

#[async_trait]
impl StreamProvider for RichProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let index = self.requests.lock().unwrap().len();
        if index == 1 {
            let results: Vec<_> = request
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::ToolResult {
                        tool_call_id,
                        content,
                        status,
                        memory,
                        ..
                    } => Some((tool_call_id, content, status, memory)),
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 2);
            let local = results.iter().find(|result| result.0 == &local_call().id).unwrap();
            assert_eq!(*local.2, trogonai_harness_types::ToolStatus::Success);
            assert!(local.1.contains(INPUT.trim()));
            let memory = local.3.as_ref().expect("rich local result memory");
            assert_eq!(memory.output_fragments(), fragments());
            let observations = memory.observations().expect("operational observations");
            assert_eq!(observations.touched_paths, [PathBuf::from(RECEIPT)]);
            assert_eq!(observations.coverage, Some(ReadCoverage::FileShown));
            let read = observations.read.as_ref().expect("actual builtin read evidence");
            assert_eq!(read.path, Path::new(SOURCE));
            assert_eq!(
                read.content_hash,
                trogonai_harness_types::ContentHash::of(INPUT.as_bytes())
            );
            assert_eq!(observations.usage.unwrap().input_tokens, 7);
            *self.received.lock().unwrap() = Some(memory.clone());
            let provider = results.iter().find(|result| result.0 == &provider_call().id).unwrap();
            assert_eq!(provider.1, PROVIDER_OUTPUT);
            assert_eq!(*provider.2, trogonai_harness_types::ToolStatus::Success);
        }
        self.clock.advance(std::time::Duration::from_millis(1000));
        self.requests.lock().unwrap().push(request);
        let answer = match index {
            0 => ProviderCompletion {
                tool_calls: vec![local_call(), provider_call()],
                ..answering(None, FinishReason::ToolCalls)
            },
            1 => answering(Some(FINAL), FinishReason::Stop),
            _ => {
                return Err(ProviderError::BadRequest("unexpected provider continuation".into()));
            }
        };
        Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
            Box::new(answer),
        ))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct RegisteredExecutor<'a>(ToolMachine<'a>);

#[async_trait(?Send)]
impl ToolExecutor for RegisteredExecutor<'_> {
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        crate::turn_execution::tests::execute_as_its_own_call(&self.0, request).await
    }

    fn format_error(&self, _name: &ToolName, error: &ToolRunError) -> String {
        error.label().into()
    }
}

fn evidence_rig(calls: &Arc<Mutex<Vec<trogonai_harness_types::ToolCallId>>>) -> Rig {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    rig.registry = Registry::new().with(Arc::new(GatherEvidence {
        spec: ToolSpec {
            name: ToolName::new("gather_evidence").unwrap(),
            description: "Read evidence and retain a receipt.".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"path":{"type":"string"},"provider_native":{"type":"boolean"}},"required":["path"]}),
            risk: trogonai_harness_contracts::ToolRisk::Reversible,
            permission_target: trogonai_harness_contracts::PermissionTarget::PathExisting,
        },
        calls: calls.clone(),
    })).unwrap();
    rig
}

fn yolo_job() -> QueuedPrompt {
    let mut job = a_named_job();
    job.permission.mode = PermissionMode::Yolo;
    job
}

fn with_evidence_tools<T>(
    rig: &Rig,
    config: &RuntimeConfig,
    files: &MemoryFileSystem,
    body: impl FnOnce(&ToolDispatchSeams<'_>) -> T,
) -> T {
    let context = ToolContext {
        cancel: config.cancel.clone(),
        trace_parent: None,
        host: memory_host(files.clone()),
        session_id: trogonai_harness_types::SessionId::new("rich-result-acceptance").unwrap(),
        call_id: local_call().id,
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
    let mutations = FileTargetPreparer::new(Arc::new(files.clone()));
    let preparation = PreparationConfig {
        judgement: &judgement,
        mutations: &mutations,
        advertised_dynamic: &[],
        cancel: &config.cancel,
        classifiers: &NoClassification,
    };
    let dispatcher =
        trogonai_harness_tooling::Dispatcher::new(rig.registry.clone(), Arc::new(trogonai_harness_contracts::AllowAll));
    let executor = RegisteredExecutor(ToolMachine {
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
        subagent: None,
    });
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |baseline| {
        let tools = ToolDispatchSeams {
            preparation: &preparation,
            executor: &executor,
            surfaces: SerialCallSurfaces { ..baseline.surfaces },
            ..*baseline
        };
        body(&tools)
    })
}

fn run_journey() -> (Rig, Arc<RichProvider>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let rig = evidence_rig(&calls);
    let config = a_config();
    let job = yolo_job();
    let files = MemoryFileSystem::new().with_file(SOURCE, INPUT);
    rig.clock.advance(std::time::Duration::from_millis(100));
    let provider = Arc::new(RichProvider {
        clock: rig.clock.clone(),
        requests: Mutex::default(),
        received: Mutex::default(),
    });
    with_evidence_tools(&rig, &config, &files, |tools| {
        rig.run_with_tools(
            &config,
            &job,
            &Serving(provider.clone()),
            &VerifiedAttachments::none(),
            Some(tools),
        )
        .unwrap();
    });
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(calls.lock().unwrap().as_slice(), &[local_call().id]);
    assert_eq!(
        futures_executor::block_on(files.read(Path::new(RECEIPT))).unwrap(),
        b"evidence gathered\n"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    (rig, provider)
}

fn durable(rig: &Rig) -> trogonai_harness_types::history::AssistantHistoryTurn {
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .expect("rich evidence survives durable encoding");
    let HistoryTurn::Assistant(answer) = restored else {
        panic!("assistant terminal history")
    };
    assert_eq!(answer.assistant, FINAL);
    assert_eq!(answer.execution.tool_steps.len(), 1);
    assert_eq!(answer.execution.tool_steps[0].tool_calls.len(), 2);
    assert_eq!(answer.execution.tool_steps[0].tool_results.len(), 2);
    *answer
}

fn result<'a>(answer: &'a trogonai_harness_types::history::AssistantHistoryTurn, id: &str) -> &'a PersistedToolResult {
    answer.execution.tool_steps[0]
        .tool_results
        .iter()
        .find(|result| result.call.as_str() == id)
        .unwrap()
}

#[test]
fn structured_json_and_resource_fragments_survive_a_completed_public_turn() {
    let (rig, provider) = run_journey();
    let answer = durable(&rig);
    let expected = provider.received.lock().unwrap().clone().unwrap();
    assert_eq!(
        result(&answer, "local-rich").memory.output_fragments(),
        expected.output_fragments()
    );
}

#[test]
fn actual_read_touched_path_coverage_and_usage_observations_survive_a_completed_public_turn() {
    let (rig, provider) = run_journey();
    let answer = durable(&rig);
    let expected = provider.received.lock().unwrap().clone().unwrap();
    assert_eq!(
        result(&answer, "local-rich").memory.observations(),
        expected.observations()
    );
    assert_eq!(
        result(&answer, "local-rich").memory.coverage(),
        Some(ReadCoverage::FileShown)
    );
}

#[test]
fn provider_execution_is_preserved_from_call_provenance_without_reexecuting_locally() {
    let (rig, _) = run_journey();
    let answer = durable(&rig);
    assert!(result(&answer, "provider-rich").provider_native);
    assert_eq!(result(&answer, "provider-rich").status, PersistedToolStatus::Success);
    assert_eq!(result(&answer, "provider-rich").output, PROVIDER_OUTPUT);
    assert!(
        answer.execution.tool_steps[0]
            .tool_calls
            .iter()
            .any(|call| call.id == provider_call().id && call.provider_result() == Some(PROVIDER_OUTPUT))
    );
}

#[test]
fn a_provider_native_argument_cannot_relabel_an_executed_local_result() {
    let (rig, provider) = run_journey();
    let answer = durable(&rig);
    assert!(!result(&answer, "local-rich").provider_native);
    assert!(
        answer.execution.tool_steps[0]
            .tool_calls
            .iter()
            .any(|call| call.id == local_call().id && call.provider_result().is_none())
    );
    assert_eq!(
        result(&answer, "local-rich").output,
        provider.requests.lock().unwrap()[1]
            .messages
            .iter()
            .find_map(|message| match message {
                Message::ToolResult {
                    tool_call_id, content, ..
                } if tool_call_id == &local_call().id => Some(content.as_str()),
                _ => None,
            })
            .unwrap()
    );
}

#[test]
fn saved_image_dedup_and_committed_call_identity_preserve_verbatim_history() {
    let mut job = a_named_job();
    let original_id = trogonai_harness_types::ToolCallId::new(format!("ghp_{}", "a".repeat(36))).unwrap();
    let verbatim = format!("API_KEY={}\n\t", "x".repeat(24));
    let call = trogonai_harness_types::ToolCall::local(
        original_id.clone(),
        ToolName::new("write_file").unwrap(),
        serde_json::json!({"path":"/w/created.txt","content":verbatim}).to_string(),
    );
    let committed = CommittedFilePresentation {
        path: "/w/created.txt".into(),
        kind: CommittedFileKind::Added,
        lines: vec![CommittedFileLine::addition(1, verbatim.clone())],
        stat: DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: None,
        after_content: Some(CommittedFileContent::inline(verbatim.clone())),
        lifecycle_id: Some(ToolLifecycleId::new(job.turn_id, original_id.clone())),
        review_lines: None,
    };
    let memory = ToolResultMemory::inline(verbatim.len(), verbatim.len(), false)
        .carrying(vec![ToolImage {
            data: "aW1hZ2U=".into(),
            mime_type: "image/png".into(),
        }])
        .saving_images("saved-image")
        .committing(committed);
    let execution = trogonai_harness_types::ExecutionMemory {
        tool_steps: vec![ToolExecutionStep::new(
            vec![call],
            vec![
                PersistedToolResult::new(
                    original_id.clone(),
                    ToolName::new("write_file").unwrap(),
                    PersistedToolStatus::Success,
                    verbatim.clone(),
                )
                .remembering(memory),
            ],
        )],
        ..Default::default()
    };
    job.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint: RecoveryCheckpoint {
            disposition: RecoveryCheckpointDisposition::Continuable,
            turn_id: NonZeroU64::new(job.turn_id.get()).unwrap(),
            user: trogonai_harness_types::UserTurn::new(job.prompt.clone()),
            assistant_source: DurableBytes::default(),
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
    let provider = Answering::with(vec![answering(Some(FINAL), FinishReason::Stop)]);
    let rig = Rig::new();
    rig.run(&a_config(), &job, &Serving(provider.clone())).unwrap();
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let finished = rig.closing.finished.lock().unwrap();
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    let HistoryTurn::Assistant(answer) = restored else {
        panic!("completed assistant turn")
    };
    let step = &answer.execution.tool_steps[0];
    assert_eq!(step.tool_calls.len(), 1);
    assert_eq!(step.tool_results.len(), 1);
    let result = &step.tool_results[0];
    assert_ne!(result.call, original_id);
    assert!(result.call.as_str().starts_with("redacted-"));
    assert_eq!(step.tool_calls[0].id, result.call);
    assert_eq!(result.output, verbatim);
    assert_eq!(result.memory.image_handle(), Some("saved-image"));
    assert!(result.memory.images().is_empty());
    let committed = result.memory.committed_file().unwrap();
    assert_eq!(committed.lifecycle_id.as_ref().unwrap().call, result.call);
    assert_eq!(committed.lines[0].text(), verbatim);
    assert_eq!(
        committed.after_content.as_ref().unwrap().as_inline(),
        Some(verbatim.as_str())
    );
}

#[test]
fn rich_fragments_and_observations_survive_a_paused_checkpoint_into_the_resumed_request() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let rig = evidence_rig(&calls);
    rig.clock.advance(std::time::Duration::from_millis(100));
    let mut config = a_config();
    config.gateway.max_provider_attempts = crate::recovery::MAX_PROVIDER_ATTEMPTS;
    let files = MemoryFileSystem::new().with_file(SOURCE, INPUT);
    let storage = StoredTurn::new(&rig, &config);
    let tool_round = vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![local_call()],
        ..answering(None, FinishReason::ToolCalls)
    })))];
    let interrupted = ScriptedRecovery::with(
        std::iter::once(tool_round)
            .chain(
                (0..crate::recovery::MAX_PROVIDER_ATTEMPTS)
                    .map(|_| fault(NetworkFailureCause::TransportInterrupted, None)),
            )
            .collect(),
    );
    with_evidence_tools(&rig, &config, &files, |tools| {
        run_recording_with_tools(&rig, &config, &yolo_job(), &interrupted, &storage, Some(tools)).unwrap();
    });
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Paused]);
    assert_eq!(calls.lock().unwrap().as_slice(), &[local_call().id]);

    let checkpoint = futures_executor::block_on(storage.persisted())
        .recovery_checkpoint
        .expect("the paused turn keeps a durable checkpoint");
    let kept = checkpoint
        .execution
        .tool_steps
        .iter()
        .flat_map(|step| &step.tool_results)
        .find(|result| result.call == local_call().id)
        .expect("the checkpoint keeps the executed local result");
    assert_eq!(kept.created_at, Some(trogonai_harness_types::UnixMillis::new(100)));
    assert_eq!(kept.memory.output_fragments(), fragments());
    assert!(kept.memory.observations().is_some());

    rig.clock.advance(std::time::Duration::from_millis(5000));
    let mut resumed = yolo_job();
    resumed.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint,
        source_already_presented: false,
    });
    let answer = ScriptedRecovery::with(vec![terminal(FINAL)]);
    with_evidence_tools(&rig, &config, &files, |tools| {
        run_recording_with_tools(&rig, &config, &resumed, &answer, &storage, Some(tools)).unwrap();
    });

    assert_eq!(answer.request_count(), 1);
    assert_eq!(calls.lock().unwrap().as_slice(), &[local_call().id]);
    assert_eq!(
        rig.ended(),
        [TurnPresentationOutcome::Paused, TurnPresentationOutcome::Completed]
    );
    let requests = answer.requests();
    let restored_time = requests[0].messages.iter().find_map(|message| match message {
        Message::ToolResult {
            tool_call_id,
            created_at,
            ..
        } if tool_call_id == &local_call().id => *created_at,
        _ => None,
    });
    assert_eq!(restored_time, Some(trogonai_harness_types::UnixMillis::new(100)));
    let memory = requests[0]
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult {
                tool_call_id, memory, ..
            } if tool_call_id == &local_call().id => memory.clone(),
            _ => None,
        })
        .expect("the resumed request replays the rich local result memory");
    assert_eq!(memory.output_fragments(), fragments());
    let observations = memory
        .observations()
        .expect("operational observations survive the checkpoint");
    assert_eq!(observations.touched_paths, [PathBuf::from(RECEIPT)]);
    assert_eq!(observations.coverage, Some(ReadCoverage::FileShown));
    let read = observations
        .read
        .as_ref()
        .expect("actual builtin read evidence survives the checkpoint");
    assert_eq!(read.path, Path::new(SOURCE));
    assert_eq!(
        read.content_hash,
        trogonai_harness_types::ContentHash::of(INPUT.as_bytes())
    );
    assert_eq!(observations.usage.unwrap().input_tokens, 7);
}

#[test]
fn live_dispatch_results_keep_acceptance_time_in_later_requests_and_durable_history() {
    let (rig, provider) = run_journey();
    let answer = durable(&rig);
    for result in &answer.execution.tool_steps[0].tool_results {
        assert_eq!(result.created_at, Some(trogonai_harness_types::UnixMillis::new(1100)));
    }
    let requests = provider.requests.lock().unwrap();
    for message in &requests[1].messages {
        if matches!(message, Message::ToolResult { .. }) {
            let encoded = serde_json::to_value(message).unwrap();
            assert_eq!(encoded.get("created_at"), Some(&serde_json::json!(1100)));
        }
    }
}
