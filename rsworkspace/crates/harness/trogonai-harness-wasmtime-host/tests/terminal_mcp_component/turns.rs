use super::*;
use std::sync::atomic::AtomicUsize;
use trogonai_harness_host::Severity;
use trogonai_harness_host_native::language_services::LspComponent;
use trogonai_harness_lsp::{LspConfig, ServerSpec};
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
