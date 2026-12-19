use super::*;

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use trogonai_harness_contracts::{Tool, ToolContext, ToolError, ToolOutcome, ToolSpec};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::{MemoryFileSystem, SequentialEntropy, memory_host};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::grant::{SessionGrant, SessionGrants};
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::call_target::{CallJudgement, NoDynamicTools};
use trogonai_harness_tooling::command_contract::CommandStatus;
use trogonai_harness_tooling::managed_execution::{Snapshot, SnapshotState};
use trogonai_harness_tooling::managed_execution_contract::{Backend, Persistence};
use trogonai_harness_tooling::mutation_commit::ApplyEnvironment;
use trogonai_harness_tooling::run_command::CommandHost;
use trogonai_harness_tooling::{AutomaticReview, HostSandboxDefault};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolReadEvidence};
use trogonai_harness_workspace::{AccessScope, PathResolver, WorkspaceRoot};

use crate::parallel_execution::ToolRunError;
use crate::permission_ladder::TurnCallPermission;
use crate::prompt_queue::{SteeringBoundaryKind, SteeringBoundaryResult};
use crate::runtime_config::{ProgressEvidenceCapacity, StalledRoundLimit, ToolProgressPolicy};
use crate::runtime_deps::{GrantPropagation, ToolExecutor};
use crate::tool_contracts::{ToolExecutionRequest, ToolExecutionResult, ToolExecutionStatus};
use crate::tool_preparation::{NoClassification, PreparationConfig};
use crate::tool_runtime::{FileMutationMachine, ToolMachine};

const REPETITIONS: usize = 12;
const ADVANCING_ROUNDS: usize = 14;
const SENTINEL: &str = "The scripted sentinel was reached.";
const ARTIFACT: &str = "committed artifact\n";
const FIRST_EFFECT_TEXT: &str = "Saving the artifact before checking evidence.";
const PREMATURE_ANSWER_STEP: usize = 7;
const PREMATURE_ANSWER: &str = "The evidence looks complete to me.";
const STEERING: &str = "Keep checking a.txt until it changes.";
const QUIET_POLLS: usize = 20;
const QUIET_POLL_WAIT: Duration = Duration::from_secs(5);
const LONG_POLL_WAIT: Duration = Duration::from_secs(300);
const OVERSIZED_BATCH: usize = 257;
const LIVE_SESSION: &str = "shell-r";

#[derive(Clone, Copy)]
enum Script {
    RepeatedRead,
    RepeatedFailure,
    AlternatingReads,
    DuplicateProviderResult,
    ChangedReadHash,
    NewFileEvidence,
    EffectThenRepeatedRead,
    CancelAtStall,
    ReorderedJson,
    DistinctSilentProbes,
    RepeatedSilentProbe,
    SteeredAtTheThreshold,
    SteeredAfterAnAnswer,
    QuietCommandPolledUntilItFinishes,
    QuietCommandPolledPastTheWaitLimit,
    RepeatedShellCommand,
    RepeatedOversizedBatch,
    RepeatedReadUntilWarned,
}

impl Script {
    fn rounds(self) -> usize {
        match self {
            Self::ChangedReadHash
            | Self::NewFileEvidence
            | Self::DistinctSilentProbes
            | Self::RepeatedReadUntilWarned => ADVANCING_ROUNDS,
            Self::EffectThenRepeatedRead => REPETITIONS + 1,
            Self::SteeredAfterAnAnswer => PREMATURE_ANSWER_STEP + 8,
            Self::QuietCommandPolledUntilItFinishes => QUIET_POLLS + 1,
            Self::QuietCommandPolledPastTheWaitLimit => 2 * QUIET_POLLS,
            _ => REPETITIONS,
        }
    }

    const fn calls_per_step(self) -> usize {
        match self {
            Self::RepeatedOversizedBatch => OVERSIZED_BATCH,
            _ => 1,
        }
    }

    const fn poll_wait(self) -> Duration {
        match self {
            Self::QuietCommandPolledPastTheWaitLimit => LONG_POLL_WAIT,
            _ => QUIET_POLL_WAIT,
        }
    }

    fn calls(self, step: usize) -> Vec<ToolCall> {
        match self {
            Self::RepeatedOversizedBatch => (0..OVERSIZED_BATCH)
                .map(|file| {
                    ToolCall::local(
                        ToolCallId::new(format!("tool-{step}-{file}")).unwrap(),
                        ToolName::new("read_file").unwrap(),
                        serde_json::json!({"path":format!("batch-{file}.txt")}).to_string(),
                    )
                })
                .collect(),
            _ => vec![self.call(step)],
        }
    }

    fn tool_rounds_before(self, step: usize) -> usize {
        match self {
            Self::DuplicateProviderResult => usize::from(step > 0),
            Self::SteeredAfterAnAnswer => step - usize::from(step > PREMATURE_ANSWER_STEP),
            _ => step,
        }
    }

    fn steering(self) -> Option<SteerOnce> {
        match self {
            Self::SteeredAtTheThreshold => Some(SteerOnce {
                kind: SteeringBoundaryKind::Model,
                at: ToolProgressPolicy::DEFAULT.stall_limit().get() + 2,
                seen: 0,
            }),
            Self::SteeredAfterAnAnswer => Some(SteerOnce {
                kind: SteeringBoundaryKind::Finalizing,
                at: 1,
                seen: 0,
            }),
            _ => None,
        }
    }

    fn call(self, step: usize) -> ToolCall {
        if matches!(self, Self::DuplicateProviderResult) {
            return ToolCall::provider_executed(
                ToolCallId::new("provider-repeat").unwrap(),
                ToolName::new("read_file").unwrap(),
                r#"{"path":"provider-only.txt"}"#.into(),
                "provider evidence".into(),
            );
        }
        let id = ToolCallId::new(format!("tool-{step}")).unwrap();
        if matches!(
            self,
            Self::QuietCommandPolledUntilItFinishes | Self::QuietCommandPolledPastTheWaitLimit
        ) {
            let arguments = if step == 0 {
                serde_json::json!({"action":"run", "command":"sleep 600"})
            } else {
                serde_json::json!({
                    "action":"interact",
                    "session_id":LIVE_SESSION,
                    "chars":"",
                    "yield_time_ms":self.poll_wait().as_millis(),
                })
            };
            return ToolCall::local(id, ToolName::new("shell").unwrap(), arguments.to_string());
        }
        if matches!(self, Self::RepeatedShellCommand) {
            return ToolCall::local(
                id,
                ToolName::new("shell").unwrap(),
                serde_json::json!({"action":"run", "command":"cat stable.txt"}).to_string(),
            );
        }
        if matches!(self, Self::ReorderedJson) {
            return ToolCall::local(id, ToolName::new("read_json_evidence").unwrap(), "{}".into());
        }
        if matches!(self, Self::DistinctSilentProbes | Self::RepeatedSilentProbe) {
            let target = if matches!(self, Self::DistinctSilentProbes) {
                format!("host-{step}")
            } else {
                "host-0".to_owned()
            };
            return ToolCall::local(
                id,
                ToolName::new("silent_probe").unwrap(),
                serde_json::json!({"target": target}).to_string(),
            );
        }
        if matches!(self, Self::EffectThenRepeatedRead) && step == 0 {
            return ToolCall::local(
                id,
                ToolName::new("write_file").unwrap(),
                serde_json::json!({"path":"artifact.txt", "content":ARTIFACT}).to_string(),
            );
        }
        let path = match self {
            Self::RepeatedFailure => "directory",
            Self::AlternatingReads if step % 2 == 1 => "b.txt",
            Self::NewFileEvidence => {
                return ToolCall::local(
                    id,
                    ToolName::new("read_file").unwrap(),
                    serde_json::json!({"path":format!("evidence-{step}.txt")}).to_string(),
                );
            }
            _ => "a.txt",
        };
        let arguments = if matches!(self, Self::RepeatedRead) && step % 2 == 1 {
            format!(r#"{{ "start_line": 1, "line_count": 1, "path": "{path}" }}"#)
        } else {
            serde_json::json!({"path":path, "start_line":1, "line_count":1}).to_string()
        };
        ToolCall::local(id, ToolName::new("read_file").unwrap(), arguments)
    }

    fn narration(self, step: usize) -> Option<String> {
        if matches!(self, Self::DuplicateProviderResult) {
            None
        } else if matches!(self, Self::EffectThenRepeatedRead) && step == 0 {
            Some(FIRST_EFFECT_TEXT.into())
        } else {
            Some(format!("Inspecting the evidence, round {step}."))
        }
    }
}

fn assert_pairs(messages: &[Message], expected: usize) {
    let mut calls = BTreeMap::new();
    let mut results = BTreeMap::new();
    for message in messages {
        match message {
            Message::Assistant { tool_calls, .. } => {
                for call in tool_calls {
                    assert!(calls.insert(call.id.as_str(), call.name.as_str()).is_none());
                }
            }
            Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                ..
            } => {
                assert_eq!(calls.get(tool_call_id.as_str()), Some(&tool_name.as_str()));
                assert!(!content.trim().is_empty());
                assert!(results.insert(tool_call_id.as_str(), ()).is_none());
            }
            _ => {}
        }
    }
    assert_eq!(calls.len(), expected);
    assert_eq!(
        calls.keys().copied().collect::<Vec<_>>(),
        results.keys().copied().collect::<Vec<_>>()
    );
}

struct ProgressProvider {
    script: Script,
    requests: Mutex<Vec<ProviderRequest>>,
}

struct SteerOnce {
    kind: SteeringBoundaryKind,
    at: usize,
    seen: usize,
}

impl crate::steering_guidance::SteeringBoundarySource for SteerOnce {
    fn take_steering_boundary(&mut self, _turn_id: u64, kind: SteeringBoundaryKind) -> SteeringBoundaryResult {
        if kind != self.kind {
            return SteeringBoundaryResult::None;
        }
        self.seen += 1;
        if self.seen == self.at {
            SteeringBoundaryResult::ContinueTurn(vec![STEERING.to_owned()])
        } else {
            SteeringBoundaryResult::None
        }
    }
}

struct SilentProbe {
    spec: ToolSpec,
}

#[async_trait(?Send)]
impl Tool for SilentProbe {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text("ok"))
    }
}

struct JsonEvidence {
    spec: ToolSpec,
    calls: Mutex<usize>,
}

#[async_trait(?Send)]
impl Tool for JsonEvidence {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let mut calls = self.calls.lock().unwrap();
        let members = (0..REPETITIONS)
            .map(|offset| {
                let key = (offset + *calls) % REPETITIONS;
                format!(r#""key-{key}":{key}"#)
            })
            .collect::<Vec<_>>()
            .join(",");
        *calls += 1;
        Ok(ToolOutcome::text(format!(r#"{{"nested":{{{members}}}}}"#)))
    }
}

struct ScriptedShell {
    spec: ToolSpec,
    clock: trogonai_harness_host::memory::FixedClock,
    script: Script,
    calls: Mutex<usize>,
}

impl ScriptedShell {
    fn snapshot(&self, call: usize, arguments: &serde_json::Value) -> Snapshot {
        let running = Snapshot {
            execution_id: LIVE_SESSION.to_owned(),
            command: "sleep 600".to_owned(),
            cwd: "/w".to_owned(),
            retained: true,
            state: SnapshotState::Running,
            backend: Backend::Captured,
            persistence: Persistence::Process,
            output_delta: Vec::new(),
            output_truncated: false,
            output_incomplete: false,
            duration_ms: None,
            output_file: None,
            output_framed_bytes: 0,
            stdout_bytes: 0,
            stderr_bytes: 0,
            error_name: None,
        };
        if matches!(self.script, Script::RepeatedShellCommand) {
            let output = b"stable\n".to_vec();
            return Snapshot {
                execution_id: format!("shell-run-{call}"),
                command: "cat stable.txt".to_owned(),
                retained: false,
                state: SnapshotState::Completed(CommandStatus::ExitCode(0)),
                duration_ms: Some(u64::try_from(call).unwrap() * 7 + 1),
                output_file: Some(format!("command-replay-{call:032x}.bin")),
                output_framed_bytes: 64,
                stdout_bytes: output.len(),
                output_delta: output,
                ..running
            };
        }
        if arguments["action"] == "interact" {
            self.clock.advance(self.script.poll_wait());
        }
        if matches!(self.script, Script::QuietCommandPolledUntilItFinishes) && call == QUIET_POLLS {
            let output = b"done\n".to_vec();
            return Snapshot {
                retained: false,
                state: SnapshotState::Completed(CommandStatus::ExitCode(0)),
                duration_ms: Some(u64::try_from(QUIET_POLL_WAIT.as_millis()).unwrap() * 20),
                stdout_bytes: output.len(),
                output_delta: output,
                ..running
            };
        }
        running
    }
}

#[async_trait(?Send)]
impl Tool for ScriptedShell {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let call = {
            let mut calls = self.calls.lock().unwrap();
            let call = *calls;
            *calls += 1;
            call
        };
        let snapshot = self.snapshot(call, &arguments);
        let body = trogonai_harness_tools::shell::format_snapshot(&snapshot, None).unwrap();
        let mut metadata = trogonai_harness_tools::shell::PublishedMetadata::default();
        trogonai_harness_tools::shell::publish_snapshot_metadata(&snapshot, true, false, &mut metadata);
        let mut outcome = ToolOutcome::text(body);
        outcome.is_error = trogonai_harness_tools::shell::snapshot_failed(&snapshot);
        outcome.artifacts = metadata
            .tool_result_memory
            .and_then(|memory| memory.artifacts().cloned())
            .map(Box::new);
        Ok(outcome)
    }
}

#[async_trait]
impl StreamProvider for ProgressProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let mut requests = self.requests.lock().unwrap();
        let step = requests.len();
        assert!(step <= self.script.rounds(), "finite script must not be exceeded");
        assert_pairs(
            &request.messages,
            self.script.tool_rounds_before(step) * self.script.calls_per_step(),
        );
        if let Some(previous) = requests.last() {
            assert!(request.messages.starts_with(&previous.messages));
        }
        assert!(request.tools.iter().any(|spec| spec.name.as_str() == "read_file"));
        let script = match self.script {
            Script::RepeatedReadUntilWarned if warnings(&request) > 0 => Script::NewFileEvidence,
            script => script,
        };
        requests.push(request);
        let completion = if step == self.script.rounds() {
            answering(Some(SENTINEL), FinishReason::Stop)
        } else if matches!(self.script, Script::SteeredAfterAnAnswer) && step == PREMATURE_ANSWER_STEP {
            answering(Some(PREMATURE_ANSWER), FinishReason::Stop)
        } else {
            ProviderCompletion {
                content: self.script.narration(step),
                tool_calls: script.calls(step),
                finish_reason: Some(FinishReason::ToolCalls),
                ..ProviderCompletion::default()
            }
        };
        let mut events = Vec::new();
        if let Some(content) = &completion.content {
            events.push(Ok(StreamEvent::Content(content.clone())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct NoGrantPropagation;

#[async_trait(?Send)]
impl GrantPropagation for NoGrantPropagation {
    async fn retain(&self, _grant: &SessionGrant) {}
    async fn announce(&self, _grant: &SessionGrant) {}
}

struct ObservedResult {
    output: String,
    status: ToolExecutionStatus,
    read: Option<ToolReadEvidence>,
    committed: bool,
}

struct RegisteredExecutor<'a> {
    machine: ToolMachine<'a>,
    script: Script,
    files: MemoryFileSystem,
    results: Mutex<Vec<ObservedResult>>,
    cancel_after: usize,
}

#[async_trait(?Send)]
impl ToolExecutor for RegisteredExecutor<'_> {
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        if matches!(self.script, Script::ChangedReadHash) {
            let round = self.results.lock().unwrap().len();
            let updated = format!("stable visible evidence\nrevision={round:04}\n");
            self.files
                .write(Path::new("/w/a.txt"), updated.as_bytes())
                .await
                .unwrap();
        }
        let result = crate::turn_execution::tests::execute_as_its_own_call(&self.machine, request).await?;
        let read = result
            .tool_result_memory
            .as_ref()
            .and_then(|memory| memory.observations())
            .and_then(|observations| observations.read.clone());
        self.results.lock().unwrap().push(ObservedResult {
            output: result.model_output.clone(),
            status: result.status,
            read,
            committed: result.committed_file_handoff.is_some(),
        });
        if self.results.lock().unwrap().len() == self.cancel_after {
            self.machine.context.cancel.cancel();
        }
        Ok(result)
    }

    fn format_error(&self, _name: &ToolName, error: &ToolRunError) -> String {
        error.label().into()
    }
}

struct Journey {
    rig: Rig,
    provider: Arc<ProgressProvider>,
    files: MemoryFileSystem,
    results: Vec<ObservedResult>,
}

fn run_script(script: Script) -> Journey {
    run_script_with_policy(script, ToolProgressPolicy::default())
}

fn run_script_with_policy(script: Script, policy: ToolProgressPolicy) -> Journey {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    rig.registry = crate::turn_execution::tests::builtin_registry_without_file_tools();
    rig.registry
        .register(Arc::new(JsonEvidence {
            spec: ToolSpec {
                name: ToolName::new("read_json_evidence").unwrap(),
                description: "Read structured evidence.".into(),
                input_schema: serde_json::json!({"type":"object"}),
                risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
                permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
                permission_category: None,
            },
            calls: Mutex::default(),
        }))
        .unwrap();
    rig.registry
        .register(Arc::new(SilentProbe {
            spec: ToolSpec {
                name: ToolName::new("silent_probe").unwrap(),
                description: "Probe a target and report only success.".into(),
                input_schema: serde_json::json!({"type":"object"}),
                risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
                permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
                permission_category: None,
            },
        }))
        .unwrap();
    rig.registry
        .register(Arc::new(ScriptedShell {
            spec: trogonai_harness_tools::shell::ShellTool::new().spec().clone(),
            clock: rig.clock.clone(),
            script,
            calls: Mutex::default(),
        }))
        .unwrap();
    if let Some(steering) = script.steering() {
        *rig.steering.borrow_mut() = Some(Box::new(steering));
    }
    let mut config = a_config();
    config.tool_progress = policy;
    assert_eq!(config.steps.limit, trogonai_harness_config::MaxAgentSteps::Unbounded);
    let mut job = a_named_job();
    job.permission.mode = trogonai_harness_contracts::PermissionMode::Yolo;
    job.prompt = "Inspect the available evidence and retain any completed work.".into();
    let mut files = MemoryFileSystem::new()
        .with_file("/w/a.txt", "stable visible evidence\nrevision=0000\n")
        .with_file("/w/b.txt", "other visible evidence\n")
        .with_directory("/w/directory");
    for file in 0..OVERSIZED_BATCH {
        files = files.with_file(
            format!("/w/batch-{file}.txt"),
            format!("unchanged batch evidence {file}\n"),
        );
    }
    for step in 0..ADVANCING_ROUNDS {
        files = files.with_file(format!("/w/evidence-{step}.txt"), format!("new evidence {step}\n"));
    }
    crate::turn_execution::tests::register_file_components(&mut rig.registry, &files, "/w");
    let context = ToolContext {
        host: memory_host(files.clone()),
        cancel: config.cancel.clone(),
        trace_parent: None,
        session_id: trogonai_harness_types::SessionId::new("tool-progress-session").unwrap(),
        call_id: ToolCallId::new("initial").unwrap(),
        mode: job.permission.mode,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let root = WorkspaceRoot::new("/w").unwrap();
    let scope = AccessScope::primary_only(root.clone());
    let resolver = PathResolver::new(Arc::new(files.clone()));
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files.clone())));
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
    let rules = PermissionRuleSet::default();
    let review = AutomaticReview {
        reviewer: None,
        tracer: &rig.tracer,
    };
    let permission = TurnCallPermission::new(
        &judgement,
        &rules,
        &scope,
        None,
        &review,
        HostSandboxDefault::None,
        job.permission.mode,
        SessionGrants::new(),
        &NoGrantPropagation,
        &rig.tracer,
        trogonai_harness_host::trace::TraceContext::default(),
    );
    let entropy = SequentialEntropy::new();
    let mutation_machine = FileMutationMachine {
        environment: ApplyEnvironment {
            directories: &files,
            entropy: &entropy,
            clock: &rig.clock,
            cancel: &config.cancel,
        },
        tracer: &rig.tracer,
    };
    let dispatcher =
        trogonai_harness_tooling::Dispatcher::new(rig.registry.clone(), Arc::new(trogonai_harness_contracts::AllowAll));
    let executor = RegisteredExecutor {
        machine: ToolMachine {
            dispatcher: &dispatcher,
            context: &context,
            clock: &rig.clock,
            dynamic_tools: None,
            admission: None,
            directory: None,
            approver: None,
            mutations: Some(&mutation_machine),
            journal: None,
            script_replay: None,
            turn_source: trogonai_harness_types::TurnSource::Process,
            subagent: None,
        },
        script,
        files: files.clone(),
        results: Mutex::default(),
        cancel_after: if matches!(script, Script::CancelAtStall) {
            policy.stall_limit().get() + 1
        } else {
            usize::MAX
        },
    };
    let provider = Arc::new(ProgressProvider {
        script,
        requests: Mutex::default(),
    });
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |baseline| {
        let tools = ToolDispatchSeams {
            preparation: &preparation,
            permission: &permission,
            executor: &executor,
            surfaces: crate::step_dispatch::SerialCallSurfaces { ..baseline.surfaces },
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
    let results = executor.results.into_inner().unwrap();
    Journey {
        rig,
        provider,
        files,
        results,
    }
}

fn durable(rig: &Rig) -> trogonai_harness_types::history::AssistantHistoryTurn {
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    let HistoryTurn::Assistant(answer) = restored else {
        panic!("assistant terminal record")
    };
    *answer
}

fn assert_stalls(script: Script) -> Journey {
    assert_stalls_with_policy(script, ToolProgressPolicy::default())
}

fn assert_stalls_with_policy(script: Script, policy: ToolProgressPolicy) -> Journey {
    let journey = run_script_with_policy(script, policy);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Failed]);
    let requests = journey.provider.requests.lock().unwrap();
    assert!(requests.len() <= script.rounds(), "the sentinel must remain unused");
    assert!(requests.len() > 1);
    assert!(!journey.rig.said.text().contains(SENTINEL));
    assert!(journey.rig.traced().contains("outcome_kind=tool_progress_stalled"));
    let answer = durable(&journey.rig);
    assert!(answer.assistant.contains("observable evidence"), "{}", answer.assistant);
    assert!(!answer.assistant.contains("no effects"), "{}", answer.assistant);
    let expected = if matches!(script, Script::DuplicateProviderResult) {
        1
    } else {
        journey.results.len()
    };
    let mut history = Vec::new();
    trogonai_harness_session::append_history_messages(&mut history, &[HistoryTurn::Assistant(Box::new(answer))]);
    assert_pairs(&history, expected);
    drop(requests);
    journey
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn unchanged_reads_stop_despite_fresh_ids_narration_and_json_formatting() {
    let journey = assert_stalls(Script::RepeatedRead);
    assert!(
        journey
            .results
            .iter()
            .all(|result| result.status == ToolExecutionStatus::Success)
    );
    assert!(journey.results.windows(2).all(|pair| pair[0].output == pair[1].output));
}

/// The user messages of a request that warn of repeated steps.
fn warnings(request: &ProviderRequest) -> usize {
    request
        .messages
        .iter()
        .filter(|message| {
            matches!(message, Message::User { .. })
                && message.content().is_some_and(|content| {
                    content.starts_with("<context-note kind=\"runtime-guidance\">")
                        && content.contains("tool steps only repeated calls (most recently read_file)")
                })
        })
        .count()
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_repeating_loop_is_warned_once_in_the_user_turn_before_the_limit_stops_it() {
    let journey = assert_stalls(Script::RepeatedRead);
    let limit = ToolProgressPolicy::DEFAULT.stall_limit().get();
    assert_eq!(journey.results.len(), limit + 1, "the warning does not move the limit");
    let requests = journey.provider.requests.lock().unwrap();
    for (index, request) in requests.iter().enumerate() {
        assert_eq!(
            warnings(request),
            usize::from(index > limit / 2),
            "request {index}: warned from the fifth repeat on, and only once"
        );
    }
    assert!(journey.rig.traced().contains("tool_progress_warned"));
    let answer = durable(&journey.rig);
    assert!(
        answer.execution.context_notes.is_empty(),
        "no later turn is warned of this one"
    );
    assert!(answer.execution.steering.is_empty());
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_model_that_changes_course_when_warned_finishes_the_turn() {
    let journey = run_script(Script::RepeatedReadUntilWarned);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(journey.results.len(), ADVANCING_ROUNDS);
    assert_eq!(durable(&journey.rig).assistant, SENTINEL);
    let requests = journey.provider.requests.lock().unwrap();
    assert_eq!(warnings(requests.last().unwrap()), 1);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_turn_that_keeps_finding_new_evidence_is_never_warned() {
    let journey = run_script(Script::NewFileEvidence);
    let requests = journey.provider.requests.lock().unwrap();
    assert!(requests.iter().all(|request| warnings(request) == 0));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn identical_failures_stop_despite_growing_escalation_guidance() {
    let journey = assert_stalls(Script::RepeatedFailure);
    assert!(
        journey
            .results
            .iter()
            .all(|result| result.status == ToolExecutionStatus::Failure)
    );
    assert!(journey.results.windows(2).all(|pair| pair[0].output == pair[1].output));
    let requests = journey.provider.requests.lock().unwrap();
    assert!(requests.last().unwrap().messages.iter().any(|message| matches!(
        message, Message::ToolResult {content, ..} if content.contains("This exact call has already failed")
    )));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_short_cycle_of_known_results_stops_with_unique_ids_and_changing_narration() {
    let journey = assert_stalls(Script::AlternatingReads);
    assert!(journey.results.len() > 2);
    assert_ne!(journey.results[0].output, journey.results[1].output);
    assert_eq!(journey.results[0].output, journey.results[2].output);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn repeated_already_recorded_provider_results_stop_without_duplicate_pairs() {
    let journey = assert_stalls(Script::DuplicateProviderResult);
    assert!(journey.results.is_empty(), "provider work cannot execute locally");
    assert_eq!(durable(&journey.rig).execution.tool_steps.len(), 1);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn changed_read_hashes_are_progress_even_when_visible_output_stays_identical() {
    let journey = run_script(Script::ChangedReadHash);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(journey.provider.requests.lock().unwrap().len(), ADVANCING_ROUNDS + 1);
    assert_eq!(durable(&journey.rig).assistant, SENTINEL);
    assert_eq!(journey.results.len(), ADVANCING_ROUNDS);
    assert!(journey.results.windows(2).all(|pair| pair[0].output == pair[1].output));
    for (index, result) in journey.results.iter().enumerate() {
        let read = result.read.as_ref().expect("actual registered read evidence");
        assert!(
            journey.results[..index]
                .iter()
                .all(|previous| previous.read.as_ref().unwrap().content_hash != read.content_hash)
        );
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn materially_new_file_evidence_can_advance_beyond_the_stall_threshold() {
    let journey = run_script(Script::NewFileEvidence);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(journey.provider.requests.lock().unwrap().len(), ADVANCING_ROUNDS + 1);
    let answer = durable(&journey.rig);
    assert_eq!(answer.assistant, SENTINEL);
    assert_eq!(answer.execution.tool_steps.len(), ADVANCING_ROUNDS);
    assert_eq!(journey.results.len(), ADVANCING_ROUNDS);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_stalled_turn_keeps_completed_effects_pairs_and_streamed_partial_text() {
    let journey = assert_stalls(Script::EffectThenRepeatedRead);
    assert_eq!(journey.files.snapshot("/w/artifact.txt").as_deref(), Some(ARTIFACT));
    assert_eq!(journey.results.iter().filter(|result| result.committed).count(), 1);
    assert!(journey.rig.said.text().contains(FIRST_EFFECT_TEXT));
    let answer = durable(&journey.rig);
    assert_eq!(
        answer.execution.tool_steps[0].assistant.as_deref(),
        Some(FIRST_EFFECT_TEXT)
    );
    assert!(
        answer.execution.tool_steps[0].tool_results[0]
            .memory
            .committed_file()
            .is_some()
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn advancing_evidence_beyond_a_tiny_tracking_budget_keeps_the_turn_going() {
    let policy = ToolProgressPolicy::default()
        .with_evidence_capacity(ProgressEvidenceCapacity::new(NonZeroUsize::new(2).unwrap()));
    let journey = run_script_with_policy(Script::NewFileEvidence, policy);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(journey.provider.requests.lock().unwrap().len(), ADVANCING_ROUNDS + 1);
    assert_eq!(journey.results.len(), ADVANCING_ROUNDS);
    assert_eq!(durable(&journey.rig).assistant, SENTINEL);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_tiny_tracking_budget_still_stops_unchanged_reads() {
    let policy = ToolProgressPolicy::default()
        .with_evidence_capacity(ProgressEvidenceCapacity::new(NonZeroUsize::new(1).unwrap()));
    assert_stalls_with_policy(Script::RepeatedRead, policy);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn the_same_advancing_sequence_completes_under_sufficient_configured_capacity() {
    let policy = ToolProgressPolicy::default()
        .with_stall_limit(StalledRoundLimit::new(NonZeroUsize::new(2).unwrap()))
        .with_evidence_capacity(ProgressEvidenceCapacity::new(NonZeroUsize::new(16).unwrap()));
    let journey = run_script_with_policy(Script::NewFileEvidence, policy);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(journey.results.len(), ADVANCING_ROUNDS);
    assert_eq!(durable(&journey.rig).assistant, SENTINEL);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn cancellation_during_the_threshold_result_preserves_prior_pairs_and_takes_precedence() {
    let journey = run_script(Script::CancelAtStall);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Interrupted]);
    assert!(!journey.rig.traced().contains("outcome_kind=tool_progress_stalled"));
    let finished = journey.rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    let HistoryTurn::Interrupted(interrupted) = &restored else {
        panic!("interrupted terminal record")
    };
    let execution = restored.execution().unwrap();
    assert!(execution.tool_steps.len() >= ToolProgressPolicy::default().stall_limit().get());
    let count = execution
        .tool_steps
        .iter()
        .map(|step| step.tool_calls.len())
        .sum::<usize>()
        + usize::from(interrupted.tool_call.is_some());
    let mut history = Vec::new();
    trogonai_harness_session::append_history_messages(&mut history, &[restored]);
    assert_pairs(&history, count);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn equivalent_nested_json_key_orders_stop_as_unchanged_evidence() {
    let journey = assert_stalls(Script::ReorderedJson);
    let outputs = journey
        .results
        .iter()
        .map(|result| result.output.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(outputs.len(), ToolProgressPolicy::default().stall_limit().get() + 1);
    let semantic = journey
        .results
        .iter()
        .map(|result| serde_json::from_str::<serde_json::Value>(&result.output).unwrap())
        .collect::<Vec<_>>();
    assert!(semantic.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_silent_tool_called_with_new_arguments_each_round_is_progress() {
    let journey = run_script(Script::DistinctSilentProbes);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(journey.results.len(), ADVANCING_ROUNDS);
    assert!(journey.results.windows(2).all(|pair| pair[0].output == pair[1].output));
    assert_eq!(durable(&journey.rig).assistant, SENTINEL);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_silent_tool_called_with_the_same_arguments_each_round_stops() {
    let journey = assert_stalls(Script::RepeatedSilentProbe);
    assert!(journey.results.windows(2).all(|pair| pair[0].output == pair[1].output));
}

fn steered(requests: &[ProviderRequest]) -> bool {
    requests.iter().any(|request| {
        request.messages.iter().any(|message| {
            matches!(message, Message::User { .. })
                && message.content().is_some_and(|content| content.contains(STEERING))
        })
    })
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn steering_at_the_stall_threshold_gives_the_turn_a_fresh_allowance() {
    let journey = run_script(Script::SteeredAtTheThreshold);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(!journey.rig.traced().contains("outcome_kind=tool_progress_stalled"));
    assert_eq!(journey.results.len(), REPETITIONS);
    assert!(steered(&journey.provider.requests.lock().unwrap()));
    assert_eq!(durable(&journey.rig).assistant, SENTINEL);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn steering_that_continues_an_answered_step_gives_the_turn_a_fresh_allowance() {
    let journey = run_script(Script::SteeredAfterAnAnswer);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(!journey.rig.traced().contains("outcome_kind=tool_progress_stalled"));
    assert_eq!(journey.results.len(), Script::SteeredAfterAnAnswer.rounds() - 1);
    assert!(steered(&journey.provider.requests.lock().unwrap()));
    assert_eq!(durable(&journey.rig).assistant, SENTINEL);
}

fn shell_results(journey: &Journey) -> Vec<trogonai_harness_tools::shell::ShellEvidence> {
    journey
        .results
        .iter()
        .map(|result| trogonai_harness_tools::shell::ShellEvidence::parse(&result.output).unwrap())
        .collect()
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn polling_a_quiet_running_command_outlasts_the_round_allowance_until_it_finishes() {
    assert!(QUIET_POLLS > ToolProgressPolicy::DEFAULT.stall_limit().get());
    let journey = run_script(Script::QuietCommandPolledUntilItFinishes);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(!journey.rig.traced().contains("outcome_kind=tool_progress_stalled"));
    assert_eq!(journey.results.len(), QUIET_POLLS + 1);
    let observed = shell_results(&journey);
    assert!(observed[..QUIET_POLLS].iter().all(|result| result.is_running()));
    assert!(
        journey.results[1..QUIET_POLLS]
            .windows(2)
            .all(|pair| pair[0].output == pair[1].output)
    );
    assert!(!observed[QUIET_POLLS].is_running());
    assert_eq!(durable(&journey.rig).assistant, SENTINEL);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn polling_a_quiet_running_command_past_the_wait_limit_names_the_command() {
    let journey = run_script(Script::QuietCommandPolledPastTheWaitLimit);
    assert_eq!(journey.rig.ended(), [TurnPresentationOutcome::Failed]);
    let traced = journey.rig.traced();
    assert!(traced.contains("outcome_kind=live_operation_wait_exceeded"));
    assert!(!traced.contains("outcome_kind=tool_progress_stalled"));
    assert!(shell_results(&journey).iter().all(|result| result.is_running()));
    let polls = journey.results.len() - 1;
    let quiet = LONG_POLL_WAIT * u32::try_from(polls - 1).unwrap();
    assert!(quiet >= ToolProgressPolicy::DEFAULT.live_wait_limit().duration());
    assert!(polls > ToolProgressPolicy::DEFAULT.stall_limit().get() / 2);
    assert!(!journey.rig.said.text().contains(SENTINEL));
    let answer = durable(&journey.rig);
    assert!(
        answer.assistant.contains(&format!("shell session {LIVE_SESSION}")),
        "{}",
        answer.assistant
    );
    assert!(
        !answer.assistant.contains("observable evidence"),
        "{}",
        answer.assistant
    );
    let mut history = Vec::new();
    trogonai_harness_session::append_history_messages(&mut history, &[HistoryTurn::Assistant(Box::new(answer))]);
    assert_pairs(&history, journey.results.len());
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_repeated_shell_command_stops_although_its_duration_and_replay_handle_change() {
    let journey = assert_stalls(Script::RepeatedShellCommand);
    assert!(journey.results.windows(2).all(|pair| pair[0].output != pair[1].output));
    let observed = shell_results(&journey);
    assert!(observed.windows(2).all(|pair| pair[0].content() == pair[1].content()));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_repeated_batch_larger_than_the_evidence_budget_stops() {
    assert!(OVERSIZED_BATCH > ToolProgressPolicy::DEFAULT.evidence_capacity().get());
    let journey = assert_stalls(Script::RepeatedOversizedBatch);
    assert!(
        journey
            .results
            .iter()
            .all(|result| result.status == ToolExecutionStatus::Success)
    );
    let rounds = journey.results.len() / OVERSIZED_BATCH;
    assert_eq!(journey.results.len(), rounds * OVERSIZED_BATCH);
    assert_eq!(rounds, ToolProgressPolicy::DEFAULT.stall_limit().get() + 1);
    // The batch's reads run concurrently, so each round records its results in
    // completion order; compare what each round observed, not that order.
    fn round_outputs(round: &[ObservedResult]) -> Vec<&str> {
        let mut outputs: Vec<&str> = round.iter().map(|result| result.output.as_str()).collect();
        outputs.sort_unstable();
        outputs
    }
    assert_eq!(
        round_outputs(&journey.results[..OVERSIZED_BATCH]),
        round_outputs(&journey.results[OVERSIZED_BATCH..2 * OVERSIZED_BATCH])
    );
}
