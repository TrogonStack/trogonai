#[path = "../support/terminal_parity_policy.rs"]
mod terminal_parity_policy;

use super::*;
use std::sync::atomic::AtomicUsize;
use trogonai_harness_host::Severity;
use trogonai_harness_host_native::language_services::LspComponent;
use trogonai_harness_lsp::{LspConfig, ServerSpec};
use trogonai_harness_permissions::PromptAnswer;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};

const PARENT_REPLY: &str = "parent finished";
const CHILD_REPLY: &str = "child answered";

#[derive(Clone, Copy)]
enum Journey {
    Child,
    Language,
}

struct TurnProvider {
    journey: Journey,
    calls: AtomicUsize,
}

#[async_trait]
impl HostProviderBackend for TurnProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let step = self.calls.fetch_add(1, Ordering::SeqCst);
        let offered = |name: &str| request.tools.iter().any(|tool| tool.name.as_str() == name);
        let mut reply = ProviderCompletion {
            usage: ProviderUsage {
                input_tokens: Some(4),
                output_tokens: Some(5),
                ..Default::default()
            },
            finish_reason: Some(FinishReason::Stop),
            ..Default::default()
        };
        match (self.journey, step) {
            (journey, 0) => {
                let (tool, arguments) = match journey {
                    Journey::Child => (
                        "subagent",
                        serde_json::json!({"request":{"action":"run","task":"Inspect the fixture"}}),
                    ),
                    Journey::Language => {
                        assert!(offered("lsp"));
                        assert!(!offered("mcp_select_tool"));
                        (
                            "run_script",
                            serde_json::json!({"code":"return await lsp.hover('main.rs', 1, 4);"}),
                        )
                    }
                };
                assert!(offered(tool), "missing {tool}");
                reply.tool_calls.push(ToolCall::local(
                    ToolCallId::new("terminal-call").expect("call"),
                    ToolName::new(tool).expect("tool"),
                    arguments.to_string(),
                ));
                reply.finish_reason = Some(FinishReason::ToolCalls);
            }
            (Journey::Child, 1) => {
                assert!(
                    !request
                        .messages
                        .iter()
                        .any(|message| matches!(message, Message::ToolResult { .. }))
                );
                reply.content = Some(CHILD_REPLY.into());
            }
            (Journey::Child, 2) | (Journey::Language, 1) => {
                let mut results = request.messages.iter().filter_map(|message| match message {
                    Message::ToolResult {
                        tool_call_id,
                        content,
                        status,
                        ..
                    } if tool_call_id.as_str() == "terminal-call" => Some((status, content)),
                    _ => None,
                });
                let (status, content) = results.next().expect("the parent receives the tool result");
                assert!(results.next().is_none(), "duplicate tool result");
                assert_eq!(*status, ToolStatus::Success, "{content}");
                match self.journey {
                    Journey::Child => assert!(content.contains(CHILD_REPLY), "{content}"),
                    Journey::Language => {
                        assert!(content.contains("fn terminal_probe"), "{content}");
                        assert!(content.contains("run_script made 1 call: lsp ok"), "{content}");
                    }
                }
                reply.content = Some(PARENT_REPLY.into());
            }
            _ => panic!("unexpected provider continuation"),
        }
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(reply)))])))
    }
}

fn with_language(state: HostState, workspace: &ImageWorkspace) -> anyhow::Result<HostState> {
    std::fs::write(workspace.0.join("Cargo.toml"), "[package]\n")?;
    std::fs::write(workspace.0.join("main.rs"), "fn terminal_probe() {}\n")?;
    let component = LspComponent::from_file(&required_component("trogonai-lsp.wasm"))?;
    let spec = ServerSpec {
        name: "fixture".into(),
        program: "python3".into(),
        args: vec![concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/lsp_fake_server.py").into()],
        env: Vec::new(),
        extensions: vec!["rs".into()],
        root_markers: vec!["Cargo.toml".into()],
        initialization_options: None,
        settings: None,
        min_severity: Severity::Error,
    };
    let sandbox = trogonai_harness_script_djs::DjsScriptSandbox::new().map_err(anyhow::Error::msg)?;
    Ok(state
        .with_language_sessions(
            Arc::new(move |roots| {
                let config = LspConfig::new(vec![spec.clone()], roots.to_vec());
                Some((component.open_session(config), Duration::from_secs(10)))
            }),
            workspace.0.clone(),
        )
        .with_script_sandbox(Arc::new(sandbox), ScriptLimits::default()))
}

async fn terminal_turn(journey: Journey) -> anyhow::Result<()> {
    let path = required_component("trogonai-term.wasm");
    let workspace = ImageWorkspace::create()?;
    let home = ImageWorkspace::create()?;
    let root = workspace.0.to_string_lossy().into_owned();
    let scope = StoreScope::isolated(trogonai_harness_session::layout::WorkspaceRoot::new(&root).expect("root"));
    let keys = Keys::default();
    let screen = Screen::default();
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(WorkspaceInfo {
            root: root.clone(),
            cwd: root,
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: false,
            permission: CommandPermission::Prompt,
        })
        .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let provider = Arc::new(TurnProvider {
        journey,
        calls: AtomicUsize::new(0),
    });
    let backend = native_image_disk::backend(&home.0, &workspace.0).await?;
    let state = HostState::native_with_wasi(HostStores::in_memory().with_sessions(backend), capabilities, wasi)
        .with_store_scope(scope)
        .with_provider_service(support::host_provider_service(provider.clone()));
    let state = match journey {
        Journey::Child => state,
        Journey::Language => with_language(state, &workspace)?,
    };
    let run = run_terminal_with_state(&path, state, Some(br#"{"model":"rust/test1"}"#.to_vec()));
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"Please inspect the workspace\r");
        screen.wait_for(|text| text.contains(PARENT_REPLY)).await?;
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("terminal timed out: {:?}", screen.text()))??;
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        match journey {
            Journey::Child => 3,
            Journey::Language => 2,
        }
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_delivers_one_child_completion_to_the_parent() -> anyhow::Result<()> {
    terminal_turn(Journey::Child).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built terminal and LSP components")]
#[tokio::test]
async fn terminal_runs_a_language_script_without_an_mcp_broker() -> anyhow::Result<()> {
    terminal_turn(Journey::Language).await
}

#[derive(Default)]
struct TerminalReports(Mutex<Vec<serde_json::Value>>);

#[async_trait]
impl trogonai_harness_host::LineSocket for TerminalReports {
    async fn exchange(
        &self,
        path: &std::path::Path,
        line: &str,
        _: Duration,
    ) -> Result<(), trogonai_harness_host::LineSocketError> {
        assert_eq!(path, std::path::Path::new("/status.sock"));
        let report: serde_json::Value = serde_json::from_str(line).expect("status hook JSON");
        if report.get("event").is_some() {
            self.0.lock().expect("reports").push(report);
        }
        Ok(())
    }
}

const QUESTIONS: [&str; 2] = ["Which color?", "Which shape?"];

struct TwoQuestions(Arc<Mutex<Vec<ProviderRequest>>>);

#[async_trait]
impl HostProviderBackend for TwoQuestions {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let mut requests = self.0.lock().expect("provider requests");
        let step = requests.len();
        requests.push(request);
        let question = QUESTIONS.get(step).expect("the plugin must veto the third request");
        let arguments =
            serde_json::json!({"questions":[{"question":question,"options":[{"label":"First"},{"label":"Second"}]}]});
        let reply = ProviderCompletion {
            tool_calls: vec![ToolCall::local(
                ToolCallId::new(format!("question-{step}")).expect("call"),
                ToolName::new("ask_user_question").expect("tool"),
                arguments.to_string(),
            )],
            finish_reason: Some(FinishReason::ToolCalls),
            ..Default::default()
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(reply)))])))
    }
}

enum TerminalPolicy {
    ModelCall,
    ModelVeto,
    Contract,
    Lifecycle(Arc<TerminalReports>),
}

impl TerminalPolicy {
    async fn install(&self, state: HostState, workspace: &ImageWorkspace) -> anyhow::Result<HostState> {
        use trogonai_harness_host::{CancelToken, model_call_plugin::fixture};
        use trogonai_harness_host_native::contract_checker::ContractCheckerComponent;
        use trogonai_harness_host_native::model_call_component::ModelCallComponent;
        use trogonai_harness_tooling::herdr::Endpoint;
        use trogonai_harness_types::contract::TaskContract;
        use trogonai_harness_wasmtime_host::component_roles::hook::{HookComponent, MultiplexerGrant};
        use trogonai_harness_wasmtime_host::{HostLifecycleHooks, engine};

        match self {
            Self::ModelCall | Self::ModelVeto => {
                Ok(state.with_model_call_component(ModelCallComponent::from_bytes(fixture::component())?))
            }
            Self::Contract => {
                let checker =
                    ContractCheckerComponent::from_file(&required_component("trogonai-contract-checker.wasm"))?;
                let mut state = state.with_contract_checker_component(checker);
                let protected = workspace.0.join("proof.txt");
                std::fs::write(&protected, "baseline")?;
                let contract = TaskContract::from_json(
                    r#"{
                    "id": "proof", "goal": "Keep proof intact", "max_attempts": 1,
                    "checks": [{"id": "unit", "run": ["must-not-run"]}], "protect": ["proof.txt"]
                }"#,
                )?;
                state.bind_host_contract(contract).await?;
                std::fs::write(protected, "changed")?;
                Ok(state)
            }
            Self::Lifecycle(reports) => {
                let endpoint = Endpoint::new(None, Some("/status.sock"), Some("w1:p1")).expect("test pane");
                let grant = MultiplexerGrant::new(endpoint, reports.clone());
                let hook = HookComponent::load(
                    &engine()?,
                    support::required_test_component("trogonai-reference-hook-status.wasm"),
                    Default::default(),
                    CancelToken::new(),
                    Some(grant),
                )
                .await?;
                Ok(state.with_lifecycle_hooks(HostLifecycleHooks::new(vec![hook])?))
            }
        }
    }
}

async fn tool_free_turn(policy: TerminalPolicy) -> anyhow::Result<(CommitReceipt, Vec<ProviderRequest>)> {
    let path = required_component("trogonai-term.wasm");
    let workspace = ImageWorkspace::create()?;
    let home = ImageWorkspace::create()?;
    let root = workspace.0.to_string_lossy().into_owned();
    let scope = StoreScope::isolated(trogonai_harness_session::layout::WorkspaceRoot::new(&root).expect("root"));
    let keys = Keys::default();
    let screen = Screen::default();
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(WorkspaceInfo {
            root: root.clone(),
            cwd: root,
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: false,
            permission: CommandPermission::Prompt,
        })
        .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider: Arc<dyn HostProviderBackend> = if matches!(policy, TerminalPolicy::ModelVeto) {
        Arc::new(TwoQuestions(requests.clone()))
    } else {
        Arc::new(ImageAnswering {
            gate: None,
            answer_prefix: "terminal answer",
            requests: requests.clone(),
        })
    };
    // ObservedSessions leaves child authority unavailable so only the selected policy can require the agent.
    let backend = native_image_disk::backend(&home.0, &workspace.0).await?;
    let (sessions, mut commits) = ObservedSessions::new(backend, &[0]);
    let signal = commits.pop().expect("first turn");
    let state = HostState::native_with_wasi(HostStores::in_memory().with_sessions(sessions), capabilities, wasi)
        .with_store_scope(scope)
        .with_provider_service(support::host_provider_service(provider));
    let state = policy.install(state, &workspace).await?;
    let run = run_terminal_with_state(&path, state, Some(br#"{"model":"rust/test1"}"#.to_vec()));
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"hello\r");
        if matches!(policy, TerminalPolicy::ModelVeto) {
            for question in QUESTIONS {
                screen.wait_for(|text| text.contains(question)).await?;
                keys.press(b"2");
            }
        }
        let receipt = committed(signal, tokio::time::Instant::now() + support::HANG_GUARD).await?;
        if matches!(policy, TerminalPolicy::Lifecycle(_)) {
            keys.press(b"/new\r");
            screen.wait_for(|text| text.contains("started a fresh session")).await?;
            keys.press(b"/resume\r");
            screen
                .wait_for(|text| text.contains("resumed the last session"))
                .await?;
        }
        keys.press(&[0x04]);
        Ok::<_, anyhow::Error>(receipt)
    };
    let (_, receipt) = tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("terminal timed out: {:?}", screen.text()))??;
    let requests = std::mem::take(&mut *requests.lock().expect("provider requests"));
    assert_eq!(
        requests.len(),
        if matches!(policy, TerminalPolicy::ModelVeto) {
            2
        } else {
            1
        }
    );
    Ok((receipt, requests))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires the built terminal")]
#[tokio::test]
async fn tool_free_terminal_applies_the_host_model_call_policy() -> anyhow::Result<()> {
    let (_, requests) = tool_free_turn(TerminalPolicy::ModelCall).await?;
    assert_eq!(
        requests[0]
            .messages
            .iter()
            .filter_map(Message::content)
            .filter(|text| *text == "[model-call-plugin] plugin note")
            .count(),
        1
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires the built terminal")]
#[tokio::test]
async fn tool_free_terminal_stops_before_the_model_call_vetoed_by_the_host() -> anyhow::Result<()> {
    let (receipt, requests) = tool_free_turn(TerminalPolicy::ModelVeto).await?;
    assert!(requests[1].messages.iter().any(|message| matches!(message,
        Message::ToolResult { status: ToolStatus::Success, content, .. } if content.contains("Second")
    )));
    let text = receipt.turn.assistant_text().expect("the veto records the step limit");
    assert!(text.contains("step limit reached"), "{text}");
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires the built terminal and contract checker"
)]
#[tokio::test]
async fn tool_free_terminal_records_the_unmet_host_contract() -> anyhow::Result<()> {
    let (receipt, _) = tool_free_turn(TerminalPolicy::Contract).await?;
    let text = receipt.turn.assistant_text().expect("recorded response");
    assert!(
        text.contains("files it protects changed") && text.contains("proof.txt"),
        "{text}"
    );
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires the built terminal and status hook"
)]
#[tokio::test]
async fn tool_free_terminal_reports_session_switches_and_the_turn_owner() -> anyhow::Result<()> {
    use serde_json::json;

    let reports = Arc::new(TerminalReports::default());
    let (receipt, _) = tool_free_turn(TerminalPolicy::Lifecycle(reports.clone())).await?;
    let events = reports.0.lock().expect("reports");
    assert_eq!(events.len(), 8, "{events:?}");
    let fresh = events[4]["session"].as_str().expect("fresh session");
    assert_ne!(fresh, receipt.id);
    let start =
        |id: &str, resumable: bool| json!({"event":"session-start", "session":id, "turn":null, "resumable":resumable});
    let end = |id: &str| json!({"event":"session-end", "session":id, "turn":null, "resumable":null});
    assert_eq!(
        *events,
        [
            start(&receipt.id, false),
            start(&receipt.id, true),
            json!({"event":"turn-start", "session":receipt.id, "turn":1, "resumable":null}),
            end(&receipt.id),
            start(fresh, false),
            end(fresh),
            start(&receipt.id, true),
            end(&receipt.id),
        ]
    );
    Ok(())
}

const CHILD_APPROVAL_CONTENT: &str = "TERMINAL_APPROVED_CHILD_READ";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildApprovalAnswer {
    Approve,
    Deny,
    GuestOnly,
    CancelThenApprove,
}

impl ChildApprovalAnswer {
    fn expected_provider_steps(self) -> usize {
        match self {
            Self::Approve | Self::Deny => 4,
            Self::GuestOnly => 3,
            Self::CancelThenApprove => 6,
        }
    }
}

/// The parent delegates one read that needs a fresh decision in each child.
struct ChildApprovalProvider {
    answer: ChildApprovalAnswer,
    control: String,
    steps: AtomicUsize,
}

#[async_trait]
impl HostProviderBackend for ChildApprovalProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let step = self.steps.fetch_add(1, Ordering::SeqCst);
        let offered = |name: &str| request.tools.iter().any(|tool| tool.name.as_str() == name);
        let finished = |completion: ProviderCompletion| -> Result<EventStream, ProviderError> {
            Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
                completion,
            )))])))
        };
        let calling = |id: &str, name: &str, arguments: String| ProviderCompletion {
            tool_calls: vec![ToolCall::local(
                ToolCallId::new(id).expect("call id"),
                ToolName::new(name).expect("tool name"),
                arguments,
            )],
            finish_reason: Some(FinishReason::ToolCalls),
            ..ProviderCompletion::default()
        };
        let delegate = |id: &str| {
            calling(
                id,
                "subagent",
                serde_json::json!({"request":{"action":"run","task":"Read the approval control"}}).to_string(),
            )
        };
        let read = |id: &str| calling(id, "read_file", serde_json::json!({"path": self.control}).to_string());
        let reply = |content: &str| ProviderCompletion {
            content: Some(content.into()),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        };
        let retry = self.answer == ChildApprovalAnswer::CancelThenApprove && step >= 2;
        let (phase, parent_call, child_call) = if retry {
            (step - 2, "terminal-call-2", "child-read-2")
        } else {
            (step, "terminal-call", "child-read")
        };
        match phase {
            0 => {
                if retry {
                    let (status, content) = single_tool_result(&request, "terminal-call");
                    assert_eq!(status, ToolStatus::Error);
                    assert!(content.contains("Session interrupted"), "{content}");
                    assert!(!content.contains(CHILD_APPROVAL_CONTENT));
                }
                assert!(offered("subagent"));
                finished(delegate(parent_call))
            }
            1 => {
                assert!(
                    !request
                        .messages
                        .iter()
                        .any(|message| matches!(message, Message::ToolResult { .. })),
                    "the child starts with no tool result"
                );
                finished(read(child_call))
            }
            2 if self.answer == ChildApprovalAnswer::GuestOnly => {
                let (status, content) = single_tool_result(&request, parent_call);
                assert_eq!(status, ToolStatus::Error);
                assert!(content.contains("child_cancelled"), "{content}");
                assert!(!content.contains(CHILD_APPROVAL_CONTENT));
                finished(reply(PARENT_REPLY))
            }
            2 => {
                let (status, content) = single_tool_result(&request, child_call);
                if self.answer == ChildApprovalAnswer::Deny {
                    assert_ne!(status, ToolStatus::Success, "{content}");
                    assert!(!content.contains(CHILD_APPROVAL_CONTENT));
                } else {
                    assert_eq!(status, ToolStatus::Success, "{content}");
                    assert!(content.contains(CHILD_APPROVAL_CONTENT), "{content}");
                }
                finished(reply(CHILD_REPLY))
            }
            3 => {
                let (status, content) = single_tool_result(&request, parent_call);
                assert_eq!(status, ToolStatus::Success, "{content}");
                assert!(content.contains(CHILD_REPLY), "{content}");
                finished(reply(PARENT_REPLY))
            }
            _ => panic!("unexpected child approval provider continuation at step {step}"),
        }
    }
}

fn single_tool_result<'a>(request: &'a ProviderRequest, call_id: &str) -> (ToolStatus, &'a str) {
    let mut results = request.messages.iter().filter_map(|message| match message {
        Message::ToolResult {
            tool_call_id,
            content,
            status,
            ..
        } if tool_call_id.as_str() == call_id => Some((*status, content.as_str())),
        _ => None,
    });
    let (status, content) = results
        .next()
        .unwrap_or_else(|| panic!("no result for {call_id}, last message: {:?}", request.messages.last()));
    assert!(
        results.next().is_none(),
        "the provider was handed a duplicate result for {call_id}"
    );
    (status, content)
}

async fn pending_approvals_cleared(
    application: &trogonai_harness_wasmtime_host::application_authority::ApplicationClient,
) -> anyhow::Result<()> {
    tokio::time::timeout(support::HANG_GUARD, async {
        loop {
            let pending = application
                .pending_approvals()
                .await
                .map_err(|error| anyhow::anyhow!("pending approvals: {error:?}"))?;
            if pending.is_empty() {
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("the pending approval was never released"))??;
    Ok(())
}

async fn assert_child_owners_released(
    backend: &dyn SessionBackend,
    scope: &StoreScope,
    parent: &trogonai_harness_types::SessionId,
    child: &trogonai_harness_types::SessionId,
) -> anyhow::Result<()> {
    let mut writer = backend
        .writer_open(scope.clone(), parent.as_str().to_owned(), child.as_str().to_owned())
        .await
        .map_err(|error| anyhow::anyhow!("reacquire canonical child writer: {error:?}"))?;
    writer
        .load()
        .await
        .map_err(|error| anyhow::anyhow!("read under reacquired child writer: {error:?}"))?;
    drop(writer);
    let mut transaction = backend
        .transaction_scope(
            scope.clone(),
            parent.as_str().to_owned(),
            child.as_str().to_owned(),
            true,
        )
        .await
        .map_err(|error| anyhow::anyhow!("reacquire child transaction: {error:?}"))?;
    for kind in [
        trogonai_harness_wasmtime_host::core::trogonstack::trogonai::scheduler_transactions::RecordKind::Control,
        trogonai_harness_wasmtime_host::core::trogonstack::trogonai::scheduler_transactions::RecordKind::Ledger,
    ] {
        let lock = transaction
            .acquire_lock(kind)
            .await
            .map_err(|error| anyhow::anyhow!("reacquire canonical child lock: {error:?}"))?;
        drop(lock);
    }
    Ok(())
}

async fn child_approval_journey(answer: ChildApprovalAnswer) -> anyhow::Result<()> {
    let path = required_component("trogonai-term.wasm");
    let workspace = ImageWorkspace::create()?;
    let home = ImageWorkspace::create()?;
    let control = workspace.0.join("approval-control");
    std::fs::write(&control, CHILD_APPROVAL_CONTENT)?;
    let root = workspace.0.to_string_lossy().into_owned();
    let scope = StoreScope::isolated(trogonai_harness_session::layout::WorkspaceRoot::new(&root).expect("root"));
    let keys = Keys::default();
    let screen = Screen::default();
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities = NativeCapabilityOptions::default()
        .with_tool_roles(support::file_tool_roles(&workspace.0).await?)
        .with_workspace_info(WorkspaceInfo {
            root: root.clone(),
            cwd: root,
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: false,
            permission: CommandPermission::Prompt,
        })
        .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let tool_calls = Arc::new(Mutex::new(Vec::new()));
    let policy = terminal_parity_policy::CountingPolicy {
        inner: trogonai_harness_wasmtime_host::NativeHostPolicy::new(capabilities),
        calls: tool_calls.clone(),
        approvals: Arc::default(),
        refuses_approvals: false,
    };
    let provider = Arc::new(ChildApprovalProvider {
        answer,
        control: control.to_string_lossy().into_owned(),
        steps: AtomicUsize::new(0),
    });
    let backend = native_image_disk::backend(&home.0, &workspace.0).await?;
    let state = terminal_parity_policy::state(policy, HostStores::in_memory().with_sessions(backend.clone()), wasi)
        .with_store_scope(scope.clone())
        .with_provider_service(support::host_provider_service(provider.clone()));
    let application = state.application_client();
    let run = run_terminal_with_state(&path, state, Some(br#"{"model":"rust/test1"}"#.to_vec()));
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"delegate sensitive child\r");
        screen
            .wait_for(|text| text.contains("1. Allow once") && text.contains("3. Deny"))
            .await?;
        let pending = application
            .pending_approvals()
            .await
            .map_err(|error| anyhow::anyhow!("pending approvals: {error:?}"))?;
        assert_eq!(
            pending.len(),
            1,
            "the terminal's child prompt matches one canonical pending approval"
        );
        assert!(
            tool_calls.lock().expect("tool calls").is_empty(),
            "no child tool is admitted before the person answers"
        );
        assert!(
            !screen.text().contains(CHILD_APPROVAL_CONTENT),
            "the unapproved read is not disclosed"
        );
        match answer {
            ChildApprovalAnswer::Approve => {
                application
                    .answer_approval(&pending[0], PromptAnswer::Once)
                    .await
                    .expect("host approves");
                assert!(
                    application
                        .answer_approval(&pending[0], PromptAnswer::Once)
                        .await
                        .is_err()
                );
                keys.press(b"1");
                screen.wait_for(|text| text.contains(PARENT_REPLY)).await?;
                pending_approvals_cleared(&application).await?;
                assert_eq!(
                    *tool_calls.lock().expect("tool calls"),
                    vec![("read_file".to_owned(), "child-read".to_owned())],
                    "the approved read reaches the host exactly once"
                );
            }
            ChildApprovalAnswer::Deny => {
                application
                    .answer_approval(&pending[0], PromptAnswer::Deny)
                    .await
                    .expect("host denies");
                keys.press(b"3");
                screen.wait_for(|text| text.contains(PARENT_REPLY)).await?;
                pending_approvals_cleared(&application).await?;
                assert!(
                    tool_calls.lock().expect("tool calls").is_empty(),
                    "a denied read never reaches the host"
                );
                assert!(
                    !screen.text().contains(CHILD_APPROVAL_CONTENT),
                    "a denied read discloses nothing"
                );
            }
            ChildApprovalAnswer::GuestOnly => {
                keys.press(b"1");
                screen.wait_for(|text| text.contains(PARENT_REPLY)).await?;
                pending_approvals_cleared(&application).await?;
                assert!(tool_calls.lock().expect("tool calls").is_empty());
                assert!(!screen.text().contains(CHILD_APPROVAL_CONTENT));
            }
            ChildApprovalAnswer::CancelThenApprove => {
                let parent = pending[0].approval().root_id.clone();
                let child = pending[0].approval().child_id.clone();
                keys.press(&[3]);
                screen.wait_for(|text| text.contains("cancelled")).await?;
                pending_approvals_cleared(&application).await?;
                assert_child_owners_released(backend.as_ref(), &scope, &parent, &child).await?;
                assert!(
                    tool_calls.lock().expect("tool calls").is_empty(),
                    "the cancelled child's read never runs"
                );
                // After the turn ends the old answer key is only composer text.
                keys.press(b"1");
                keys.press(&[127]);
                let before = screen.text().len();
                keys.press(b"delegate the child again\r");
                screen
                    .wait_for(|text| text[before..].contains("1. Allow once") && text[before..].contains("3. Deny"))
                    .await?;
                assert!(
                    tool_calls.lock().expect("tool calls").is_empty(),
                    "no stale approval lets the next child run"
                );
                assert!(
                    application
                        .answer_approval(&pending[0], PromptAnswer::Once)
                        .await
                        .is_err()
                );
                let fresh = application.pending_approvals().await.expect("new child approval");
                assert_eq!(fresh.len(), 1);
                application
                    .answer_approval(&fresh[0], PromptAnswer::Once)
                    .await
                    .expect("host approves the new call");
                keys.press(b"1");
                screen.wait_for(|text| text.contains(PARENT_REPLY)).await?;
                pending_approvals_cleared(&application).await?;
                assert_eq!(
                    *tool_calls.lock().expect("tool calls"),
                    vec![("read_file".to_owned(), "child-read-2".to_owned())],
                    "only the freshly approved read reaches the host, once"
                );
            }
        }
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };
    let (ran, person) = tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("child approval journey timed out: {:?}", screen.text()))?;
    person.map_err(|error| anyhow::anyhow!("{error}: {:?}", screen.text()))?;
    ran?;
    assert_eq!(
        provider.steps.load(Ordering::SeqCst),
        answer.expected_provider_steps(),
        "no duplicate or missing provider step"
    );
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-term.wasm and file tool components"
)]
#[tokio::test]
async fn terminal_child_permission_approval_runs_the_call_once() -> anyhow::Result<()> {
    child_approval_journey(ChildApprovalAnswer::Approve).await
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-term.wasm and file tool components"
)]
#[tokio::test]
async fn terminal_child_permission_denial_never_runs_the_call() -> anyhow::Result<()> {
    child_approval_journey(ChildApprovalAnswer::Deny).await
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-term.wasm and file tool components"
)]
#[tokio::test]
async fn terminal_cancel_with_a_pending_child_approval_leaves_no_stale_approval() -> anyhow::Result<()> {
    child_approval_journey(ChildApprovalAnswer::CancelThenApprove).await
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built terminal and file tool components"
)]
#[tokio::test]
async fn terminal_child_cannot_authorize_a_read_with_a_guest_key_alone() -> anyhow::Result<()> {
    child_approval_journey(ChildApprovalAnswer::GuestOnly).await
}
