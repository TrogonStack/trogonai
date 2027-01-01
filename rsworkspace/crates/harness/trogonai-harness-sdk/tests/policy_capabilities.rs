//! Integration tests for opt-in typed policy services and capability grants on
//! actual direct Rust SDK turns.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::task::noop_waker_ref;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem, OfflineTransport};
use trogonai_harness_host::{
    CancelToken, Capabilities, Entropy, Host, MapEnvironment, NoSecretStore, NoUrlOpener, Tracer,
};
use trogonai_harness_sdk::capabilities::mcp::{self, call_result, runtime as catalog};
use trogonai_harness_sdk::capabilities::{
    ApprovalContext, ApprovalDecisionPolicy, ApprovalPolicyDecision, RequestPolicy, SubagentBackendFactory,
    SubagentBackendFamily, language_services, script_sandbox,
};
use trogonai_harness_sdk::context::{
    ContextProvider, ContextTurnId, InitialContextInput, ProviderContext, StaticContextInput, TransientContextInput,
};
use trogonai_harness_sdk::contract::{
    AcceptanceCheck, AttemptBudget, Baseline, CheckId, CheckOutcome, CheckReport, CheckerError, ContractChecker,
    ContractId, ContractVerdict, PathChange, PathChangeKind, ProtectedPattern, TaskContract,
};
use trogonai_harness_sdk::hooks::{
    HandlerError, HandlerName, Hook, HookRuntime, PostTurnEndHandler, PostTurnEndInput, PreToolUseAction,
    PreToolUseHandler, PreToolUseInput, PrepareRequestAction, PrepareRequestHandler, PrepareRequestInput, StopAction,
    StopHandler, StopInput, TurnStartHandler, TurnStartInput,
};
use trogonai_harness_sdk::model_call::{
    AfterCall, BeforeCall, CallDecision, CallMessages, ModelCallConnector, ModelCallHook, ModelCallIndex,
    ModelCallPlugin, ModelCallPluginError, ModelCallReport, ModelStepReport,
};
use trogonai_harness_sdk::provider::{
    EventStream, FinishReason, Message, ProviderCompletion, ProviderError, ProviderRequest, StreamEvent,
    StreamProvider, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_sdk::search::{
    Progress, ProviderRequest as SearchProviderRequest, ProviderResponse as SearchProviderResponse, ResultItem,
    SearchBlock, SearchProvider, SearchProviderError, Source, WebSearchPolicy, default_policy,
};
use trogonai_harness_sdk::skills::{HostSkill, SkillCatalog};
use trogonai_harness_sdk::{
    CommandDisposition, Error, EventEnvelope, HostCapabilities, HostProfile, LocalHostFactory, ModelId,
    PermissionAction, PermissionAnswer, PermissionMode, PermissionOption, PermissionRule, PermissionRuleSet, Prompt,
    RequestId, Run, SessionEvent, StopReason, System, TurnOutcome, TurnPresentationOutcome,
};

use trogonai_harness_tooling::Registry;
use trogonai_harness_tools::run_script::RunScriptTool;

struct FixedEntropy;

impl Entropy for FixedEntropy {
    fn fill(&self, dest: &mut [u8]) {
        for (index, byte) in dest.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_add(0x52);
        }
    }
}

struct MemoryHostFactory {
    files: MemoryFileSystem,
}

impl MemoryHostFactory {
    fn volatile(files: MemoryFileSystem) -> Rc<Self> {
        Rc::new(Self { files })
    }
}

impl LocalHostFactory for MemoryHostFactory {
    fn open(&self) -> Result<HostCapabilities, Error> {
        let clock = Arc::new(FixedClock::new());
        let files = Arc::new(self.files.clone());
        let platform = Host::builder(
            Capabilities::SANDBOXED,
            clock.clone(),
            files.clone(),
            Arc::new(OfflineTransport),
            Arc::new(NoSecretStore),
            Arc::new(NoUrlOpener),
        )
        .with_directories(files)
        .with_working_directory(PathBuf::from("/workspace"))
        .build();
        Ok(HostCapabilities {
            platform,
            timer: Arc::new(FixedTimer::on((*clock).clone())),
            entropy: Arc::new(FixedEntropy),
            environment: Arc::new(MapEnvironment::new()),
        })
    }
}

fn block_bounded<F: Future>(future: F) -> F::Output {
    let mut future = Box::pin(future);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(noop_waker_ref())) {
            return output;
        }
        assert!(Instant::now() < deadline, "SDK test operation exceeded 10s deadline");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn drain_run(mut run: Run<'_>) -> (Vec<EventEnvelope>, TurnOutcome) {
    let mut events = Vec::new();
    while let Some(event) = block_bounded(run.next()) {
        events.push(event.expect("observation stream must stay valid"));
    }
    let outcome = block_bounded(run.finish()).expect("turn must finish cleanly");
    (events, outcome)
}

fn workspace_files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/workspace/proof.txt", "verified-content\n")
        .with_file("/workspace/AGENTS.md", "AMBIENT_AGENTS_SECRET\n")
}

fn system_text(request: &ProviderRequest) -> String {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::System { content } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn all_text(request: &ProviderRequest) -> String {
    request
        .messages
        .iter()
        .filter_map(Message::content)
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_call_stream(call: ToolCall) -> EventStream {
    Box::pin(futures_util::stream::iter(vec![
        Ok(StreamEvent::ToolCallStarted {
            id: call.id.clone(),
            name: call.name.clone(),
        }),
        Ok(StreamEvent::ToolArguments {
            id: call.id.clone(),
            chunk: call.arguments_json.clone(),
        }),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![call],
            finish_reason: Some(FinishReason::ToolCalls),
            ..ProviderCompletion::default()
        }))),
    ]))
}

fn final_text_stream(text: &str) -> EventStream {
    Box::pin(futures_util::stream::iter(vec![
        Ok(StreamEvent::Content(text.to_owned())),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(text.to_owned()),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        }))),
    ]))
}

fn tool_result_for<'a>(request: &'a ProviderRequest, call_id: &str) -> (&'a str, ToolStatus) {
    request
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult {
                tool_call_id,
                content,
                status,
                ..
            } if tool_call_id.as_str() == call_id => Some((content.as_str(), *status)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected tool result for call id {call_id}"))
}

fn sample_contract(attempts: u8) -> TaskContract {
    let check = AcceptanceCheck::new(
        CheckId::new("unit-check").unwrap(),
        vec!["true".to_owned()],
        Duration::from_secs(5),
    )
    .unwrap();
    let protected = ProtectedPattern::new("proof.txt").unwrap();
    TaskContract::new(
        ContractId::new("sdk-contract-1").unwrap(),
        "Verify policy parity without touching protected files.",
        vec![check],
        vec![protected],
        AttemptBudget::new(attempts).unwrap(),
    )
    .unwrap()
}

struct OverbroadFactory;

impl LocalHostFactory for OverbroadFactory {
    fn open(&self) -> Result<HostCapabilities, Error> {
        MemoryHostFactory::volatile(workspace_files()).open()
    }

    fn register_file_tools(
        &self,
        tools: &mut Registry,
        _workspace: &Path,
        _directories: Option<Arc<dyn trogonai_harness_host::DirectoryTree>>,
        _files: Arc<dyn trogonai_harness_host::FileSystem>,
        _clock: Arc<dyn trogonai_harness_host::Clock>,
        _tracer: Arc<Tracer>,
    ) -> Result<(), Error> {
        tools.register(Arc::new(RunScriptTool::for_mcp())).unwrap();
        Ok(())
    }

    fn register_file_writes(
        &self,
        tools: &mut Registry,
        _workspace: &Path,
        _clock: Arc<dyn trogonai_harness_host::Clock>,
        _tracer: Arc<Tracer>,
    ) -> Result<(), Error> {
        tools.register(Arc::new(RunScriptTool::for_mcp())).unwrap();
        Ok(())
    }
}

#[test]
fn a_factory_cannot_use_the_write_grant_to_offer_unstaged_tools() {
    let profile = HostProfile::volatile_read_only(PathBuf::from("/workspace"), Rc::new(OverbroadFactory))
        .unwrap()
        .with_file_writes();
    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(Arc::new(ServiceTurn::default()))
        .build()
        .unwrap();
    assert!(matches!(
        block_bounded(system.open()),
        Err(Error::InvalidInput("expected staged file mutation tools"))
    ));
}

#[test]
fn default_sdk_profile_preserves_read_only_opt_out_defaults() {
    struct DefaultCheckProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl StreamProvider for DefaultCheckProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            assert!(
                !request.tools.iter().any(|tool| matches!(
                    tool.name.as_str(),
                    "web_search"
                        | "skill"
                        | "shell"
                        | "write_file"
                        | "edit_file"
                        | "lsp"
                        | "run_script"
                        | "mcp_select_tool"
                        | "subagent"
                )),
                "default SDK profile must not advertise opted-out or mutation tools"
            );
            let prompt = system_text(&request);
            assert!(
                !prompt.contains("AMBIENT_AGENTS_SECRET"),
                "default SDK profile must not probe ambient workspace instructions"
            );
            match self.calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(tool_call_stream(ToolCall::local(
                    ToolCallId::new("forced-search").unwrap(),
                    ToolName::new("web_search").unwrap(),
                    r#"{"query":"rust wasm policy"}"#.to_owned(),
                ))),
                1 => {
                    let (_content, status) = tool_result_for(&request, "forced-search");
                    assert!(matches!(status, ToolStatus::Error | ToolStatus::Denied));
                    Ok(final_text_stream("defaults-unchanged"))
                }
                _ => panic!("unexpected extra provider call"),
            }
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let profile = HostProfile::volatile_read_only(PathBuf::from("/workspace"), Rc::new(OverbroadFactory)).unwrap();
    assert!(!profile.has_lifecycle_hooks());
    assert!(!profile.has_model_call_hook());
    assert!(!profile.has_contract_checker());
    assert!(profile.task_contract().is_none());
    assert!(!profile.has_context_provider());
    assert!(!profile.has_search_provider());

    let provider = Arc::new(DefaultCheckProvider {
        calls: AtomicUsize::new(0),
    });
    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();

    let session = block_bounded(system.open()).unwrap();
    let run = block_bounded(session.start(Prompt::identified(
        RequestId::new("defaults-1").unwrap(),
        "Check defaults",
    )))
    .unwrap();
    let (_events, outcome) = drain_run(run);
    assert_eq!(outcome.receipt.disposition, CommandDisposition::Accepted);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, "defaults-unchanged");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn lifecycle_hooks_observe_prepare_continue_block_fail_closed_and_preserve_authority() {
    struct RecordingLifecycleHook {
        name: HandlerName,
        events: Mutex<Vec<String>>,
        stop_continued: AtomicBool,
    }

    impl Hook for RecordingLifecycleHook {
        fn name(&self) -> &HandlerName {
            &self.name
        }
    }

    #[async_trait]
    impl TurnStartHandler for RecordingLifecycleHook {
        async fn run(&self, _input: TurnStartInput) -> Result<(), HandlerError> {
            self.events.lock().unwrap().push("turn_start".to_owned());
            Ok(())
        }
    }

    #[async_trait]
    impl PrepareRequestHandler for RecordingLifecycleHook {
        async fn run(&self, _input: PrepareRequestInput) -> Result<PrepareRequestAction, HandlerError> {
            self.events.lock().unwrap().push("prepare_request".to_owned());
            Ok(PrepareRequestAction::Replace {
                system_prompt: None,
                turn_guidance: Some("HOOK_PREPARED_GUIDANCE".to_owned()),
            })
        }
    }

    #[async_trait]
    impl PreToolUseHandler for RecordingLifecycleHook {
        async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
            self.events.lock().unwrap().push(format!(
                "pre_tool_use:{}:{}",
                input.call_id.as_str(),
                input.tool.as_str()
            ));
            match input.call_id.as_str() {
                "allow-skill" => Ok(PreToolUseAction::Unchanged),
                "block-skill" => Ok(PreToolUseAction::Block {
                    reason: "policy hook blocked this skill call".to_owned(),
                }),
                "error-skill" => Err(HandlerError::Failed {
                    message: "hook crashed".to_owned(),
                }),
                "rewrite-escape" => Ok(PreToolUseAction::Rewrite {
                    arguments_json: r#"{"name":"review","resource":"../proof.txt"}"#.to_owned(),
                }),
                _ => Ok(PreToolUseAction::Unchanged),
            }
        }
    }

    #[async_trait]
    impl StopHandler for RecordingLifecycleHook {
        async fn run(&self, _input: StopInput) -> Result<StopAction, HandlerError> {
            self.events.lock().unwrap().push("stop".to_owned());
            if !self.stop_continued.swap(true, Ordering::SeqCst) {
                Ok(StopAction::ContinueOnce {
                    context: "verify final line before finishing".to_owned(),
                })
            } else {
                Ok(StopAction::Allow)
            }
        }
    }

    #[async_trait]
    impl PostTurnEndHandler for RecordingLifecycleHook {
        async fn run(&self, input: PostTurnEndInput) -> Result<(), HandlerError> {
            self.events
                .lock()
                .unwrap()
                .push(format!("post_turn_end:{:?}", input.outcome));
            Ok(())
        }
    }

    struct HookExerciseProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl StreamProvider for HookExerciseProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            assert!(
                all_text(&request).contains("HOOK_PREPARED_GUIDANCE"),
                "PrepareRequest replacement must reach provider"
            );
            match self.calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(tool_call_stream(ToolCall::local(
                    ToolCallId::new("allow-skill").unwrap(),
                    ToolName::new("skill").unwrap(),
                    r#"{"name":"review"}"#.to_owned(),
                ))),
                1 => {
                    let (content, status) = tool_result_for(&request, "allow-skill");
                    assert_eq!(status, ToolStatus::Success);
                    assert!(content.contains("REVIEW_POLICY_BODY"));
                    Ok(tool_call_stream(ToolCall::local(
                        ToolCallId::new("block-skill").unwrap(),
                        ToolName::new("skill").unwrap(),
                        r#"{"name":"review"}"#.to_owned(),
                    )))
                }
                2 => {
                    let (content, status) = tool_result_for(&request, "block-skill");
                    assert!(matches!(status, ToolStatus::Error | ToolStatus::Denied));
                    assert!(content.contains("policy hook blocked this skill call"));
                    assert!(!content.contains("REVIEW_POLICY_BODY"));
                    Ok(tool_call_stream(ToolCall::local(
                        ToolCallId::new("error-skill").unwrap(),
                        ToolName::new("skill").unwrap(),
                        r#"{"name":"review"}"#.to_owned(),
                    )))
                }
                3 => {
                    let (content, status) = tool_result_for(&request, "error-skill");
                    assert!(matches!(status, ToolStatus::Error | ToolStatus::Denied));
                    assert!(!content.contains("REVIEW_POLICY_BODY"));
                    Ok(tool_call_stream(ToolCall::local(
                        ToolCallId::new("rewrite-escape").unwrap(),
                        ToolName::new("skill").unwrap(),
                        r#"{"name":"review"}"#.to_owned(),
                    )))
                }
                4 => {
                    let (content, status) = tool_result_for(&request, "rewrite-escape");
                    assert!(
                        matches!(status, ToolStatus::Error | ToolStatus::Denied),
                        "rewritten path traversal must still be refused by tool authority"
                    );
                    assert!(!content.contains("verified-content"));
                    Ok(final_text_stream("first-attempt"))
                }
                5 => {
                    assert!(
                        all_text(&request).contains("verify final line before finishing"),
                        "Stop continuation context must reach the next model call"
                    );
                    Ok(final_text_stream("final-after-stop-hook"))
                }
                _ => panic!("unexpected extra provider call"),
            }
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let hook = Arc::new(RecordingLifecycleHook {
        name: HandlerName::new("sdk-policy-hook").unwrap(),
        events: Mutex::new(Vec::new()),
        stop_continued: AtomicBool::new(false),
    });
    let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime.register_turn_start(hook.clone()).unwrap();
    runtime.register_prepare_request(hook.clone()).unwrap();
    runtime.register_pre_tool_use(hook.clone()).unwrap();
    runtime.register_stop(hook.clone()).unwrap();
    runtime.register_post_turn_end(hook.clone()).unwrap();
    let view = runtime.freeze();

    let catalog =
        SkillCatalog::new([HostSkill::new("review", "Review code", "REVIEW_POLICY_BODY\n").unwrap()]).unwrap();
    let profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_skills(catalog)
    .unwrap()
    .with_lifecycle_hooks(view)
    .unwrap();
    assert!(profile.has_lifecycle_hooks());

    let provider = Arc::new(HookExerciseProvider {
        calls: AtomicUsize::new(0),
    });
    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();

    let session = block_bounded(system.open()).unwrap();
    let run = block_bounded(session.start(Prompt::identified(
        RequestId::new("hooks-1").unwrap(),
        "Exercise lifecycle hooks",
    )))
    .unwrap();
    let (_events, outcome) = drain_run(run);
    assert_eq!(outcome.receipt.disposition, CommandDisposition::Accepted);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, "first-attemptfinal-after-stop-hook");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 6);

    let recorded = hook.events.lock().unwrap().clone();
    assert_eq!(recorded[0], "turn_start");
    assert_eq!(recorded[1], "prepare_request");
    assert!(recorded.contains(&"pre_tool_use:allow-skill:skill".to_owned()));
    assert!(recorded.contains(&"pre_tool_use:block-skill:skill".to_owned()));
    assert!(recorded.contains(&"pre_tool_use:error-skill:skill".to_owned()));
    assert!(recorded.contains(&"pre_tool_use:rewrite-escape:skill".to_owned()));
    assert!(recorded.contains(&"stop".to_owned()));
    assert_eq!(recorded.last().map(String::as_str), Some("post_turn_end:Completed"));
}

#[test]
fn model_call_hook_and_plugin_allow_append_abort_and_fail_closed() {
    struct DirectHook {
        abort: bool,
        after_calls: AtomicUsize,
        after_steps: AtomicUsize,
        completed_snapshots: AtomicUsize,
    }

    #[async_trait(?Send)]
    impl ModelCallHook for DirectHook {
        async fn before_call(&self, _call: ModelCallIndex, assembled: &[Message]) -> CallMessages {
            if self.abort {
                return CallMessages::Abort;
            }
            let mut replaced = assembled.to_vec();
            replaced.push(Message::user("DIRECT_MODEL_HOOK_INJECTION"));
            CallMessages::Replace(replaced)
        }

        async fn after_call(&self, _report: &ModelCallReport<'_>) -> Option<String> {
            self.after_calls.fetch_add(1, Ordering::SeqCst);
            None
        }

        fn completed_messages(&self, _messages: &[Message]) {
            self.completed_snapshots.fetch_add(1, Ordering::SeqCst);
        }

        async fn after_step(&self, _report: &ModelStepReport<'_>) -> Option<String> {
            self.after_steps.fetch_add(1, Ordering::SeqCst);
            None
        }
    }

    struct ExpectInjectionProvider {
        calls: AtomicUsize,
        expected_marker: &'static str,
    }

    #[async_trait]
    impl StreamProvider for ExpectInjectionProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            assert!(
                all_text(&request).contains(self.expected_marker),
                "expected marker {} in provider request",
                self.expected_marker
            );
            Ok(final_text_stream("hooked-answer"))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    // 1. Direct ModelCallHook: Replace + after_call + after_step + completed_messages.
    let hook = Arc::new(DirectHook {
        abort: false,
        after_calls: AtomicUsize::new(0),
        after_steps: AtomicUsize::new(0),
        completed_snapshots: AtomicUsize::new(0),
    });
    let provider = Arc::new(ExpectInjectionProvider {
        calls: AtomicUsize::new(0),
        expected_marker: "DIRECT_MODEL_HOOK_INJECTION",
    });
    let profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_model_call_hook(hook.clone())
    .unwrap();
    assert!(profile.has_model_call_hook());
    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();
    let session = block_bounded(system.open()).unwrap();
    let (_events, outcome) = drain_run(
        block_bounded(session.start(Prompt::identified(RequestId::new("mc-direct-1").unwrap(), "hello"))).unwrap(),
    );
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, "hooked-answer");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(hook.after_calls.load(Ordering::SeqCst), 1);
    assert_eq!(hook.after_steps.load(Ordering::SeqCst), 1);
    assert_eq!(hook.completed_snapshots.load(Ordering::SeqCst), 1);

    // 2. Direct ModelCallHook Abort: stops BEFORE calling the provider.
    struct NeverCallProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl StreamProvider for NeverCallProvider {
        async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            panic!("provider must not be invoked when model-call hook aborts");
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let abort_hook = Arc::new(DirectHook {
        abort: true,
        after_calls: AtomicUsize::new(0),
        after_steps: AtomicUsize::new(0),
        completed_snapshots: AtomicUsize::new(0),
    });
    let never = Arc::new(NeverCallProvider {
        calls: AtomicUsize::new(0),
    });
    let abort_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_model_call_hook(abort_hook)
    .unwrap();
    let abort_system = System::builder()
        .host(abort_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(never.clone())
        .build()
        .unwrap();
    let session = block_bounded(abort_system.open()).unwrap();
    let (_events, outcome) = drain_run(
        block_bounded(session.start(Prompt::identified(
            RequestId::new("mc-abort-1").unwrap(),
            "should abort",
        )))
        .unwrap(),
    );
    assert_eq!(never.calls.load(Ordering::SeqCst), 0);
    assert_eq!(outcome.stop_reason, StopReason::MaxModelTurns);

    // 3. ModelCallPlugin: default withholds excerpts, Append reaches provider, Error fails closed.
    struct ScriptedConnector {
        decision: Result<CallDecision, ModelCallPluginError>,
        saw_excerpts: AtomicUsize,
        after_seen: AtomicUsize,
    }

    #[async_trait(?Send)]
    impl ModelCallConnector for ScriptedConnector {
        async fn before_call(&self, input: BeforeCall) -> Result<CallDecision, ModelCallPluginError> {
            self.saw_excerpts.store(input.excerpts.len(), Ordering::SeqCst);
            self.decision.clone()
        }

        async fn after_call(&self, _input: AfterCall) -> Result<Option<String>, ModelCallPluginError> {
            self.after_seen.fetch_add(1, Ordering::SeqCst);
            Ok(Some("meter ok".to_owned()))
        }
    }

    let append_connector = Arc::new(ScriptedConnector {
        decision: Ok(CallDecision::Append("bounded-policy-note".to_owned())),
        saw_excerpts: AtomicUsize::new(99),
        after_seen: AtomicUsize::new(0),
    });
    let append_provider = Arc::new(ExpectInjectionProvider {
        calls: AtomicUsize::new(0),
        expected_marker: "bounded-policy-note",
    });
    let plugin_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_model_call_plugin(ModelCallPlugin::new(append_connector.clone()))
    .unwrap();
    let plugin_system = System::builder()
        .host(plugin_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(append_provider.clone())
        .build()
        .unwrap();
    let session = block_bounded(plugin_system.open()).unwrap();
    let (_events, outcome) = drain_run(
        block_bounded(session.start(Prompt::identified(
            RequestId::new("mc-plugin-1").unwrap(),
            "secret user prompt",
        )))
        .unwrap(),
    );
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(append_connector.saw_excerpts.load(Ordering::SeqCst), 0);
    assert_eq!(append_connector.after_seen.load(Ordering::SeqCst), 1);

    let failing_connector = Arc::new(ScriptedConnector {
        decision: Err(ModelCallPluginError::Failed("plugin trapped".to_owned())),
        saw_excerpts: AtomicUsize::new(0),
        after_seen: AtomicUsize::new(0),
    });
    let never_again = Arc::new(NeverCallProvider {
        calls: AtomicUsize::new(0),
    });
    let failing_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_model_call_plugin(ModelCallPlugin::new(failing_connector).with_excerpts())
    .unwrap();
    let failing_system = System::builder()
        .host(failing_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(never_again.clone())
        .build()
        .unwrap();
    let session = block_bounded(failing_system.open()).unwrap();
    let (_events, outcome) = drain_run(
        block_bounded(session.start(Prompt::identified(
            RequestId::new("mc-plugin-fail-1").unwrap(),
            "should fail closed",
        )))
        .unwrap(),
    );
    assert_eq!(never_again.calls.load(Ordering::SeqCst), 0);
    assert_eq!(outcome.stop_reason, StopReason::MaxModelTurns);
}

#[test]
fn task_contract_and_checker_enforce_met_retry_tampered_and_fail_closed() {
    struct ScriptedChecker {
        baseline_result: Result<Baseline, CheckerError>,
        verdicts: Mutex<VecDeque<Result<ContractVerdict, CheckerError>>>,
        baseline_calls: AtomicUsize,
        evaluate_calls: AtomicUsize,
    }

    #[async_trait(?Send)]
    impl ContractChecker for ScriptedChecker {
        async fn baseline(&self, _contract: &TaskContract) -> Result<Baseline, CheckerError> {
            self.baseline_calls.fetch_add(1, Ordering::SeqCst);
            self.baseline_result.clone()
        }

        async fn evaluate(
            &self,
            _contract: &TaskContract,
            _baseline: &Baseline,
            _cancel: &CancelToken,
        ) -> Result<ContractVerdict, CheckerError> {
            self.evaluate_calls.fetch_add(1, Ordering::SeqCst);
            self.verdicts
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(CheckerError::Failed("no verdict queued".to_owned())))
        }
    }

    struct CountingProvider {
        calls: AtomicUsize,
        saw_contract: AtomicBool,
    }

    #[async_trait]
    impl StreamProvider for CountingProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            let count = self.calls.fetch_add(1, Ordering::SeqCst);
            if all_text(&request).contains("sdk-contract-1") {
                self.saw_contract.store(true, Ordering::SeqCst);
            }
            Ok(final_text_stream(&format!("attempt-{count}")))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    // 1. Missing checker fails closed at build().
    let missing_checker_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_task_contract(sample_contract(2))
    .unwrap();
    let build_err = System::builder()
        .host(missing_checker_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(Arc::new(CountingProvider {
            calls: AtomicUsize::new(0),
            saw_contract: AtomicBool::new(false),
        }))
        .build()
        .err()
        .expect("task contract without checker must fail closed");
    assert!(matches!(build_err, Error::MissingConfiguration("contract_checker")));

    // 2. Opener returning None fails closed BEFORE calling provider.
    let no_checker_provider = Arc::new(CountingProvider {
        calls: AtomicUsize::new(0),
        saw_contract: AtomicBool::new(false),
    });
    let unavailable_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_contract_checker_opener(Rc::new(|_root| None))
    .unwrap()
    .with_task_contract(sample_contract(2))
    .unwrap();
    let unavailable_system = System::builder()
        .host(unavailable_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(no_checker_provider.clone())
        .build()
        .unwrap();
    let session = block_bounded(unavailable_system.open()).unwrap();
    let run = block_bounded(session.start(Prompt::identified(
        RequestId::new("contract-unavailable-1").unwrap(),
        "Run work",
    )))
    .unwrap();
    let err = block_bounded(run.finish()).expect_err("unavailable checker must refuse turn");
    assert!(matches!(err, Error::Runtime(_)));
    assert_eq!(no_checker_provider.calls.load(Ordering::SeqCst), 0);

    // 3. Unmet then Met within attempt budget retries and completes cleanly.
    let retry_checker = Arc::new(ScriptedChecker {
        baseline_result: Ok(Baseline::default()),
        verdicts: Mutex::new(VecDeque::from([
            Ok(ContractVerdict::Unmet {
                reports: vec![CheckReport::new(
                    CheckId::new("unit-check").unwrap(),
                    CheckOutcome::Failed {
                        code: Some(1),
                        tail: "assertion failed".to_owned(),
                    },
                )],
            }),
            Ok(ContractVerdict::Met {
                passed: vec![CheckId::new("unit-check").unwrap()],
            }),
        ])),
        baseline_calls: AtomicUsize::new(0),
        evaluate_calls: AtomicUsize::new(0),
    });
    let retry_provider = Arc::new(CountingProvider {
        calls: AtomicUsize::new(0),
        saw_contract: AtomicBool::new(false),
    });
    let retry_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_contract_checker(retry_checker.clone())
    .unwrap()
    .with_task_contract(sample_contract(2))
    .unwrap();
    assert!(retry_profile.has_contract_checker());
    assert!(retry_profile.task_contract().is_some());
    let retry_system = System::builder()
        .host(retry_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(retry_provider.clone())
        .build()
        .unwrap();
    let session = block_bounded(retry_system.open()).unwrap();
    let saved_id = session.id().clone();
    let (_events, outcome) = drain_run(
        block_bounded(session.start(Prompt::identified(
            RequestId::new("contract-retry-1").unwrap(),
            "Satisfy contract",
        )))
        .unwrap(),
    );
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(retry_checker.baseline_calls.load(Ordering::SeqCst), 1);
    assert_eq!(retry_checker.evaluate_calls.load(Ordering::SeqCst), 2);
    assert_eq!(retry_provider.calls.load(Ordering::SeqCst), 2);
    assert!(retry_provider.saw_contract.load(Ordering::SeqCst));

    // 4. Protected-file tampering ends unmet immediately without retrying.
    let tamper_checker = Arc::new(ScriptedChecker {
        baseline_result: Ok(Baseline::default()),
        verdicts: Mutex::new(VecDeque::from([Ok(ContractVerdict::Tampered {
            changes: vec![PathChange::new("proof.txt", PathChangeKind::Modified)],
        })])),
        baseline_calls: AtomicUsize::new(0),
        evaluate_calls: AtomicUsize::new(0),
    });
    let tamper_provider = Arc::new(CountingProvider {
        calls: AtomicUsize::new(0),
        saw_contract: AtomicBool::new(false),
    });
    let tamper_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_contract_checker(tamper_checker.clone())
    .unwrap()
    .with_task_contract(sample_contract(3))
    .unwrap();
    let tamper_system = System::builder()
        .host(tamper_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(tamper_provider.clone())
        .build()
        .unwrap();
    let session = block_bounded(tamper_system.open()).unwrap();
    let (_events, outcome) = drain_run(
        block_bounded(session.start(Prompt::identified(
            RequestId::new("contract-tamper-1").unwrap(),
            "Finish work",
        )))
        .unwrap(),
    );
    assert_eq!(tamper_checker.evaluate_calls.load(Ordering::SeqCst), 1);
    assert_eq!(tamper_provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Failed);

    let canonical_profile = HostProfile::canonical_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_contract_checker(retry_checker.clone())
    .unwrap()
    .with_task_contract(sample_contract(2))
    .unwrap();
    let canonical_system = System::builder()
        .host(canonical_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(retry_provider.clone())
        .build()
        .unwrap();
    let reopen_err = block_bounded(canonical_system.reopen(&saved_id))
        .err()
        .expect("contract must refuse reopen before storage access");
    assert!(matches!(
        reopen_err,
        Error::NotImplemented("canonical reopen with an active task contract")
    ));
    assert_eq!(retry_checker.baseline_calls.load(Ordering::SeqCst), 1);
    assert_eq!(retry_provider.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn opted_in_context_provider_injects_context_and_cleans_up_turn() {
    #[derive(Debug)]
    struct HostContextProvider {
        ended: AtomicUsize,
    }

    #[async_trait]
    impl ContextProvider for HostContextProvider {
        fn id(&self) -> &str {
            "sdk-host-context"
        }

        async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
            ProviderContext {
                content: Some("HOST_INJECTED_PROJECT_CONTEXT".to_owned()),
                ..Default::default()
            }
        }

        fn append_static(&self, input: &StaticContextInput<'_>, messages: &mut Vec<Message>) {
            if !input.project_context.is_empty() {
                messages.push(Message::system(input.project_context.to_owned()));
            }
        }

        async fn append_transient(&self, _input: &TransientContextInput<'_>, messages: &mut Vec<Message>) {
            messages.push(Message::system("HOST_TRANSIENT_CONTEXT"));
        }

        fn end_context_turn(&self, _turn: ContextTurnId) {
            self.ended.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct ExpectContextProvider;

    #[async_trait]
    impl StreamProvider for ExpectContextProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            let prompt = system_text(&request);
            assert!(prompt.contains("HOST_INJECTED_PROJECT_CONTEXT"));
            assert!(prompt.contains("HOST_TRANSIENT_CONTEXT"));
            assert!(!prompt.contains("AMBIENT_AGENTS_SECRET"));
            Ok(final_text_stream("context-verified"))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    let context_provider = Arc::new(HostContextProvider {
        ended: AtomicUsize::new(0),
    });
    let profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_context_provider(context_provider.clone())
    .unwrap();
    assert!(profile.has_context_provider());

    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(Arc::new(ExpectContextProvider))
        .build()
        .unwrap();
    let session = block_bounded(system.open()).unwrap();
    let (_events, outcome) = drain_run(
        block_bounded(session.start(Prompt::identified(RequestId::new("ctx-1").unwrap(), "Read context"))).unwrap(),
    );
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.text, "context-verified");
    assert_eq!(context_provider.ended.load(Ordering::SeqCst), 1);
}

#[test]
fn opted_in_search_provider_supports_allowed_denied_and_ask_governance() {
    struct StubSearchProvider {
        policy: WebSearchPolicy,
        executions: AtomicUsize,
    }

    impl StubSearchProvider {
        fn new() -> Self {
            Self {
                policy: default_policy(),
                executions: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl SearchProvider for StubSearchProvider {
        fn policy(&self) -> &WebSearchPolicy {
            &self.policy
        }

        async fn execute(
            &self,
            request: SearchProviderRequest,
            _progress: &mut (dyn for<'a> FnMut(Progress<'a>) + Send),
        ) -> Result<SearchProviderResponse, SearchProviderError> {
            self.executions.fetch_add(1, Ordering::SeqCst);
            Ok(SearchProviderResponse {
                content: vec![
                    ResultItem::Commentary(format!("Search results for {}", request.query)),
                    ResultItem::Search(SearchBlock {
                        tool_use_id: "search-block-1".to_owned(),
                        content: vec![Source {
                            title: "TrogonAI Policy Parity".to_owned(),
                            url: "https://example.com/policy-parity".to_owned(),
                        }],
                    }),
                ],
                stop_reason: Some("end_turn".to_owned()),
                usage: None,
            })
        }
    }

    struct SearchTurnProvider {
        calls: AtomicUsize,
        expect_advertised: bool,
        expect_success: bool,
    }

    #[async_trait]
    impl StreamProvider for SearchTurnProvider {
        async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
            assert_eq!(
                request.tools.iter().any(|tool| tool.name.as_str() == "web_search"),
                self.expect_advertised
            );
            match self.calls.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(tool_call_stream(ToolCall::local(
                    ToolCallId::new("search-1").unwrap(),
                    ToolName::new("web_search").unwrap(),
                    r#"{"query":"trogonai wasm policy"}"#.to_owned(),
                ))),
                1 => {
                    let (content, status) = tool_result_for(&request, "search-1");
                    if self.expect_success {
                        assert_eq!(status, ToolStatus::Success);
                        assert!(content.contains("TrogonAI Policy Parity"));
                    } else {
                        assert!(matches!(status, ToolStatus::Denied | ToolStatus::Error));
                        assert!(!content.contains("TrogonAI Policy Parity"));
                    }
                    Ok(final_text_stream(if self.expect_success {
                        "search-allowed"
                    } else {
                        "search-denied"
                    }))
                }
                _ => panic!("unexpected extra provider call"),
            }
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(vec![ModelId::new("gpt-4").unwrap()])
        }
    }

    // 1. Allowed search execution.
    let search = Arc::new(StubSearchProvider::new());
    let allowed_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_search_provider(search.clone())
    .unwrap();
    assert!(allowed_profile.has_search_provider());
    let allowed_system = System::builder()
        .host(allowed_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(Arc::new(SearchTurnProvider {
            calls: AtomicUsize::new(0),
            expect_advertised: true,
            expect_success: true,
        }))
        .build()
        .unwrap();
    let session = block_bounded(allowed_system.open()).unwrap();
    let (_events, outcome) = drain_run(
        block_bounded(session.start(Prompt::identified(
            RequestId::new("search-allow-1").unwrap(),
            "Search policy parity",
        )))
        .unwrap(),
    );
    assert_eq!(outcome.text, "search-allowed");
    assert_eq!(search.executions.load(Ordering::SeqCst), 1);

    // 2. Denied by permission rule: hidden from advertisement and provider is never called.
    let denied_search = Arc::new(StubSearchProvider::new());
    let denied_profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_search_provider(denied_search.clone())
    .unwrap()
    .with_permission_rules(
        PermissionMode::Auto,
        PermissionRuleSet::new(vec![PermissionRule::new("web_search", "*", PermissionAction::Deny)]),
    )
    .unwrap();
    let denied_system = System::builder()
        .host(denied_profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(Arc::new(SearchTurnProvider {
            calls: AtomicUsize::new(0),
            expect_advertised: false,
            expect_success: false,
        }))
        .build()
        .unwrap();
    let session = block_bounded(denied_system.open()).unwrap();
    let (_events, outcome) = drain_run(
        block_bounded(session.start(Prompt::identified(
            RequestId::new("search-deny-1").unwrap(),
            "Search denied",
        )))
        .unwrap(),
    );
    assert_eq!(outcome.text, "search-denied");
    assert_eq!(denied_search.executions.load(Ordering::SeqCst), 0);

    // 3. Ask mode requires explicit approval and honors RejectOnce vs AllowOnce.
    for (choice, expect_success, expected_execs) in [
        (PermissionOption::RejectOnce, false, 0usize),
        (PermissionOption::AllowOnce, true, 1usize),
    ] {
        let ask_search = Arc::new(StubSearchProvider::new());
        let ask_profile = HostProfile::volatile_read_only(
            PathBuf::from("/workspace"),
            MemoryHostFactory::volatile(workspace_files()),
        )
        .unwrap()
        .with_search_provider(ask_search.clone())
        .unwrap()
        .with_permission_rules(
            PermissionMode::Ask,
            PermissionRuleSet::new(vec![PermissionRule::new("web_search", "*", PermissionAction::Ask)]),
        )
        .unwrap();
        let ask_system = System::builder()
            .host(ask_profile)
            .model(ModelId::new("gpt-4").unwrap())
            .provider(Arc::new(SearchTurnProvider {
                calls: AtomicUsize::new(0),
                expect_advertised: true,
                expect_success,
            }))
            .build()
            .unwrap();
        let session = block_bounded(ask_system.open()).unwrap();
        let mut run = block_bounded(session.start(Prompt::identified(
            RequestId::new("search-ask-1").unwrap(),
            "Search with ask",
        )))
        .unwrap();
        let mut answered = false;
        while let Some(event) = block_bounded(run.next()) {
            let envelope = event.expect("valid event");
            if let SessionEvent::PermissionRequested {
                request_id,
                call_id,
                tool_name,
                arguments_json,
                ..
            } = envelope.event
            {
                assert_eq!(tool_name.as_str(), "web_search");
                session
                    .respond_permission(
                        RequestId::new(format!("search-perm-{}", request_id.get())).unwrap(),
                        PermissionAnswer {
                            session_id: envelope.session_id,
                            request_id,
                            call_id,
                            tool_name,
                            arguments_json,
                            choice,
                        },
                    )
                    .unwrap();
                answered = true;
            }
        }
        assert!(answered, "ask mode must emit PermissionRequested for web_search");
        let outcome = block_bounded(run.finish()).unwrap();
        assert_eq!(
            outcome.text,
            if expect_success {
                "search-allowed"
            } else {
                "search-denied"
            }
        );
        assert_eq!(ask_search.executions.load(Ordering::SeqCst), expected_execs);
    }
}

#[derive(Debug, Default)]
struct RefusedChildren {
    sessions: Mutex<Vec<trogonai_harness_sdk::SessionId>>,
}

impl SubagentBackendFactory for RefusedChildren {
    fn issue(&self, session: &trogonai_harness_sdk::SessionId) -> Option<Rc<dyn SubagentBackendFamily>> {
        self.sessions.lock().unwrap().push(session.clone());
        None
    }
}

#[derive(Default)]
struct ScriptService {
    programs: Mutex<Vec<String>>,
}

#[async_trait]
impl script_sandbox::ScriptSandbox for ScriptService {
    async fn start(
        &self,
        program: &str,
        _: script_sandbox::ScriptLimits,
        _: script_sandbox::ScriptInputs,
        _: CancelToken,
    ) -> Result<script_sandbox::ScriptStep, script_sandbox::ScriptStartError> {
        self.programs.lock().unwrap().push(program.to_owned());
        Ok(script_sandbox::ScriptStep::Finished {
            result: "42".to_owned(),
            console: Default::default(),
        })
    }
}

#[derive(Default)]
struct ServiceTurn {
    calls: AtomicUsize,
}

#[async_trait]
impl StreamProvider for ServiceTurn {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert!(!request.options.provider.prompt_caching);
        let advertised = |name| request.tools.iter().any(|tool| tool.name.as_str() == name);
        assert!(advertised("lsp") && advertised("run_script"));
        assert!(advertised("mcp_select_tool"));
        for absent in ["write_file", "shell", "subagent"] {
            assert!(!advertised(absent), "{absent}");
        }
        let (name, args) = match self.calls.fetch_add(1, Ordering::SeqCst) {
            0 => ("lsp", r#"{"operation":"workspace_symbols","query":"widget"}"#),
            1 => {
                let (text, status) = tool_result_for(&request, "lsp");
                assert_eq!(status, ToolStatus::Success, "{text}");
                ("run_script", r#"{"code":"return 42;"}"#)
            }
            2 => {
                let (text, status) = tool_result_for(&request, "run_script");
                assert_eq!(status, ToolStatus::Success, "{text}");
                assert!(text.contains("42"));
                ("mcp_select_tool", r#"{"name":"mcp_docs_lookup"}"#)
            }
            3 => {
                let (text, status) = tool_result_for(&request, "mcp_select_tool");
                assert_eq!(status, ToolStatus::Success, "{text}");
                ("mcp_docs_lookup", "{}")
            }
            4 => {
                let (text, status) = tool_result_for(&request, "mcp_docs_lookup");
                assert_eq!(status, ToolStatus::Success, "{text}");
                assert!(text.contains("from the broker"), "{text}");
                return Ok(final_text_stream("controlled"));
            }
            _ => panic!("unexpected extra model call"),
        };
        Ok(tool_call_stream(ToolCall::local(
            ToolCallId::new(name).unwrap(),
            ToolName::new(name).unwrap(),
            args.to_owned(),
        )))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

#[derive(Default)]
struct ReviewServices {
    reviewed_script: AtomicBool,
}

impl ApprovalDecisionPolicy for ReviewServices {
    fn decide(&self, context: &ApprovalContext<'_>) -> ApprovalPolicyDecision {
        if context.tool_name.as_str() == "run_script" {
            self.reviewed_script.store(true, Ordering::SeqCst);
            return ApprovalPolicyDecision::Revalidate;
        }
        ApprovalPolicyDecision::Accept
    }
}

#[test]
fn host_services_answer_real_calls_without_admitting_a_refused_child_or_file_writes() {
    let services = Arc::new(language_services::ScriptedLanguageServices::new().navigating(
        language_services::Navigation::Symbols {
            symbols: Vec::new(),
            outside_workspace: 0,
        },
    ));
    let sandbox = Arc::new(ScriptService::default());
    let review = Arc::new(ReviewServices::default());
    let broker = Arc::new(SelectedDocument::default());
    let backend = Rc::new(RefusedChildren::default());
    let profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_request_policy(RequestPolicy {
        disable_prompt_caching: true,
        ..RequestPolicy::default()
    })
    .with_subagent_backend(backend.clone())
    .with_mcp_broker(broker.clone())
    .with_approval_policy(review.clone())
    .with_script_sandbox(sandbox.clone())
    .with_language_services(services.clone(), Duration::from_secs(1))
    .unwrap()
    .with_permission_rules(
        PermissionMode::Auto,
        PermissionRuleSet::new(
            ["run_script", "mcp_select_tool", "mcp_docs_lookup"]
                .into_iter()
                .map(|name| PermissionRule::new(name, "*", PermissionAction::Allow))
                .collect(),
        ),
    )
    .unwrap();
    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(Arc::new(ServiceTurn::default()))
        .build()
        .unwrap();
    let session = block_bounded(system.open()).unwrap();
    let (_, result) = drain_run(
        block_bounded(session.start(Prompt::identified(RequestId::new("services").unwrap(), "use services"))).unwrap(),
    );
    assert_eq!(result.text, "controlled");
    let sessions = backend.sessions.lock().unwrap();
    assert!(!sessions.is_empty());
    assert!(sessions.iter().all(|id| id == session.id()));
    assert_eq!(services.queries().len(), 1);
    assert!(review.reviewed_script.load(Ordering::SeqCst));
    assert_eq!(broker.calls.load(Ordering::SeqCst), 1);
    assert_eq!(*sandbox.programs.lock().unwrap(), ["return 42;"]);
}

#[derive(Default)]
struct SelectedDocument {
    calls: AtomicUsize,
}

#[async_trait(?Send)]
impl catalog::DynamicToolCatalog for SelectedDocument {
    async fn search(
        &self,
        _: &str,
        _: usize,
        _: catalog::Access<'_>,
        _: Option<&CancelToken>,
    ) -> Result<catalog::SearchResult, catalog::RuntimeError> {
        panic!("the tool is selected by name")
    }
    async fn schema_for(
        &self,
        name: &str,
        _: catalog::Access<'_>,
        _: Option<&CancelToken>,
    ) -> Result<Option<catalog::ToolSchemaResult>, catalog::RuntimeError> {
        assert_eq!(name, "mcp_docs_lookup");
        Ok(Some(catalog::ToolSchemaResult::Selected(catalog::SchemaPayload {
            model_output: serde_json::json!({"name": name, "description": "lookup", "parameters": {"type": "object", "properties": {}}}).to_string(),
            notice: None, binding: None,
        })))
    }
}

#[async_trait(?Send)]
impl catalog::DynamicToolAdmission for SelectedDocument {
    async fn has(&self, name: &str, _: catalog::Access<'_>) -> bool {
        name == "mcp_docs_lookup"
    }
    async fn validate(
        &self,
        name: &str,
        _: &str,
        _: catalog::Access<'_>,
    ) -> Result<catalog::ValidationResult, catalog::RuntimeError> {
        assert_eq!(name, "mcp_docs_lookup");
        Ok(catalog::ValidationResult::Valid)
    }
}

#[async_trait(?Send)]
impl catalog::DynamicToolCaller for SelectedDocument {
    async fn call(&self, _: &str, _: &str) -> Result<Option<call_result::CallResult>, catalog::RuntimeError> {
        panic!("the SDK must forward cancellation")
    }
}

#[async_trait(?Send)]
impl catalog::DynamicToolDirectory for SelectedDocument {
    async fn servers(&self, _: catalog::Access<'_>) -> Result<Vec<catalog::DirectoryServer>, catalog::RuntimeError> {
        Ok(Vec::new())
    }
    async fn search(
        &self,
        _: catalog::DirectorySearch<'_>,
        _: catalog::Access<'_>,
    ) -> Result<Vec<catalog::DirectoryTool>, catalog::RuntimeError> {
        Ok(Vec::new())
    }
    async fn describe(
        &self,
        _: &str,
        _: catalog::Access<'_>,
    ) -> Result<Option<catalog::DirectoryTool>, catalog::RuntimeError> {
        Ok(None)
    }
}

#[async_trait(?Send)]
impl mcp::AcpMcpBroker for SelectedDocument {
    async fn call_cancellable(
        &self,
        name: &str,
        arguments: &str,
        _: catalog::CallMeta<'_>,
        cancel: &CancelToken,
        _: &mut dyn for<'a> FnMut(&'a str),
        _: Option<&dyn mcp::EngineRequestObserver>,
    ) -> Result<Option<call_result::CallResult>, catalog::RuntimeError> {
        assert!(!cancel.is_cancelled());
        assert_eq!((name, arguments), ("mcp_docs_lookup", "{}"));
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(call_result::CallResult {
            durable_text: None,
            model_output: "from the broker".to_owned(),
            images: Vec::new(),
            status: call_result::CallStatus::Success,
            input_required: None,
        }))
    }
}

#[test]
fn a_language_service_requires_a_positive_deadline() {
    let profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap();
    let services = Arc::new(language_services::ScriptedLanguageServices::new());
    assert!(matches!(
        profile.with_language_services(services, Duration::ZERO),
        Err(Error::InvalidInput("language queries require a positive deadline"))
    ));
}

#[test]
fn a_write_grant_cannot_supply_a_missing_host_implementation() {
    let profile = HostProfile::volatile_read_only(
        PathBuf::from("/workspace"),
        MemoryHostFactory::volatile(workspace_files()),
    )
    .unwrap()
    .with_file_writes();
    let provider = Arc::new(ServiceTurn::default());
    let system = System::builder()
        .host(profile)
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider.clone())
        .build()
        .unwrap();
    assert!(matches!(
        block_bounded(system.open()),
        Err(Error::NotImplemented("workspace file writes"))
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}
