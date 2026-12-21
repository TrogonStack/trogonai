use super::*;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use trogonai_harness_contracts::ToolContext;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::call_target::{CallJudgement, NoDynamicTools};
use trogonai_harness_tooling::run_command::CommandHost;
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

use crate::parallel_execution::ToolRunError;
use crate::runtime_deps::ToolExecutor;
use crate::step_dispatch::SerialCallSurfaces;
use crate::tool_contracts::{ToolExecutionRequest, ToolExecutionResult};
use crate::tool_preparation::{NoClassification, PreparationConfig};
use crate::tool_runtime::{ToolCallJournal, ToolMachine};

const FINAL_ANSWER: &str = "Verified local and provider results.";
const FIRST_IDS: &[&str] = &["provider-1", "t-read", "u-read"];
const ALL_IDS: &[&str] = &["provider-1", "t-read", "u-read", "unknown-1", "malformed-1", "read-3"];

fn local_call(id: &str, name: &str, arguments: &str) -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new(id).unwrap(),
        ToolName::new(name).unwrap(),
        arguments.into(),
    )
}

fn provider_call() -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::provider_executed(
        trogonai_harness_types::ToolCallId::new("provider-1").unwrap(),
        ToolName::new("read_file").unwrap(),
        r#"{"path":"provider-only.txt"}"#.into(),
        "provider evidence".into(),
    )
}

fn assert_pairs(messages: &[Message], expected_ids: &[&str]) {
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
                status,
                ..
            } => {
                let id = tool_call_id.as_str();
                assert_eq!(calls.get(id), Some(&tool_name.as_str()));
                assert!(results.insert(id, ()).is_none(), "duplicate result: {id}");
                let failed = matches!(id, "unknown-1" | "malformed-1");
                assert_eq!(
                    *status,
                    if failed {
                        trogonai_harness_types::ToolStatus::Error
                    } else {
                        trogonai_harness_types::ToolStatus::Success
                    },
                    "wrong status for {id}: {content}"
                );
                let expected = match id {
                    "provider-1" => "provider evidence",
                    "t-read" | "read-3" => "alpha evidence",
                    "u-read" => "beta evidence",
                    "unknown-1" | "malformed-1" => {
                        assert!(!content.trim().is_empty(), "failure must explain {id}");
                        continue;
                    }
                    _ => panic!("unplanned result: {id}"),
                };
                assert!(content.contains(expected), "wrong result for {id}: {content}");
            }
            _ => {}
        }
    }
    let mut expected = expected_ids.to_vec();
    expected.sort_unstable();
    assert_eq!(calls.keys().copied().collect::<Vec<_>>(), expected);
    assert_eq!(results.keys().copied().collect::<Vec<_>>(), expected);
}

struct JourneyProvider {
    requests: Mutex<Vec<ProviderRequest>>,
    fail_final: bool,
    stream_text: bool,
}

#[async_trait]
impl StreamProvider for JourneyProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let step = {
            let mut requests = self.requests.lock().unwrap();
            let step = requests.len();
            if let Some(previous) = requests.last() {
                assert!(request.messages.starts_with(&previous.messages));
            }
            assert_pairs(
                &request.messages,
                match step {
                    0 => &[],
                    1 => FIRST_IDS,
                    2 => ALL_IDS,
                    _ => panic!("unplanned provider continuation"),
                },
            );
            assert!(request.tools.iter().any(|tool| tool.name.as_str() == "read_file"));
            requests.push(request);
            step
        };
        let completion = match step {
            0 => ProviderCompletion {
                tool_calls: vec![
                    provider_call(),
                    local_call("t-read", "read_file", r#"{"path":"alpha.txt"}"#),
                    local_call("u-read", "read_file", r#"{"path":"beta.txt"}"#),
                ],
                ..answering(Some("Gathering evidence."), FinishReason::ToolCalls)
            },
            1 => ProviderCompletion {
                tool_calls: vec![
                    provider_call(),
                    local_call("unknown-1", "missing_tool", "{}"),
                    local_call("malformed-1", "read_file", "{"),
                    local_call("read-3", "read_file", r#"{"path":"alpha.txt"}"#),
                ],
                ..answering(
                    Some("Checking failures and repairing the read."),
                    FinishReason::ToolCalls,
                )
            },
            2 if self.fail_final => {
                return Err(ProviderError::BadRequest("final request refused".into()));
            }
            2 => answering(Some(FINAL_ANSWER), FinishReason::Stop),
            _ => unreachable!(),
        };
        let mut events = Vec::new();
        if self.stream_text
            && let Some(content) = &completion.content
        {
            events.push(Ok(StreamEvent::Content(content.clone())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

#[derive(Default)]
struct DispatchJournal(Mutex<Vec<trogonai_harness_tooling::TracedToolCall>>);

impl ToolCallJournal for DispatchJournal {
    fn record(&self, call: trogonai_harness_tooling::TracedToolCall) {
        self.0.lock().unwrap().push(call);
    }
}

struct RegisteredExecutor<'a>(ToolMachine<'a>);

#[async_trait(?Send)]
impl ToolExecutor for RegisteredExecutor<'_> {
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        crate::turn_execution::tests::execute_as_its_own_call(&self.0, request).await
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

fn run_journey(fail_final: bool, stream_text: bool) -> (Rig, Arc<JourneyProvider>) {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    let config = a_config();
    let mut job = a_named_job();
    job.permission.mode = PermissionMode::Yolo;
    let files = MemoryFileSystem::new()
        .with_file("/w/alpha.txt", "alpha evidence\n")
        .with_file("/w/beta.txt", "beta evidence\n");
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(&files, "/w");
    let context = ToolContext {
        cancel: config.cancel.clone(),
        trace_parent: None,
        host: memory_host(files.clone()),
        session_id: trogonai_harness_types::SessionId::new("loop-acceptance").unwrap(),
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
    let journal = DispatchJournal::default();
    let executor = RegisteredExecutor(ToolMachine {
        dispatcher: &dispatcher,
        context: &context,
        clock: &rig.clock,
        dynamic_tools: None,
        admission: None,
        directory: None,
        approver: None,
        mutations: None,
        journal: Some(&journal),
        script_replay: None,
        turn_source: trogonai_harness_types::TurnSource::Process,
        subagent: None,
    });
    let provider = Arc::new(JourneyProvider {
        requests: Mutex::default(),
        fail_final,
        stream_text,
    });
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |baseline| {
        let tools = ToolDispatchSeams {
            preparation: &preparation,
            executor: &executor,
            surfaces: SerialCallSurfaces {
                text: baseline.surfaces.text,
                diffs: baseline.surfaces.diffs,
                commands: baseline.surfaces.commands,
                interactive: baseline.surfaces.interactive,
                feedback: baseline.surfaces.feedback,
                committed: baseline.surfaces.committed,
                deferred: baseline.surfaces.deferred,
                language: None,
            },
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
    let mut dispatched: Vec<_> = journal
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|call| call.call_id().as_str().to_owned())
        .collect();
    dispatched.sort_unstable();
    assert_eq!(dispatched, ["read-3", "t-read", "u-read", "unknown-1"]);
    (rig, provider)
}

fn assert_durable_history(rig: &Rig, expected_outcome: TurnPresentationOutcome) {
    assert_eq!(rig.ended(), [expected_outcome]);
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    if expected_outcome == TurnPresentationOutcome::Completed {
        assert_eq!(restored.assistant_text(), Some(FINAL_ANSWER));
    } else {
        assert_ne!(restored.assistant_text(), Some(FINAL_ANSWER));
    }
    let mut messages = Vec::new();
    trogonai_harness_session::append_history_messages(&mut messages, &[restored]);
    assert_pairs(&messages, ALL_IDS);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn each_step_receives_real_tool_results_before_successful_completion() {
    for stream_text in [false, true] {
        let (rig, provider) = run_journey(false, stream_text);
        assert_eq!(provider.requests.lock().unwrap().len(), 3);
        if stream_text {
            assert!(rig.said.text().contains(FINAL_ANSWER));
        }
        assert_durable_history(&rig, TurnPresentationOutcome::Completed);
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn completed_tool_steps_do_not_turn_a_later_provider_failure_into_success() {
    let (rig, provider) = run_journey(true, true);
    assert_eq!(provider.requests.lock().unwrap().len(), 3);
    assert!(!rig.said.text().contains(FINAL_ANSWER));
    assert_durable_history(&rig, TurnPresentationOutcome::Failed);
}
