//! Canonical terminal history, ordinary children, and pending image preservation.
use super::{native_image_disk, support, terminal_artifact, terminal_tools_ui};
use async_trait::async_trait;
use futures_util::stream;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use terminal_tools_ui::{Keys, Screen, ScriptedTerminal};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_session::{
    durable_state::{DurableSessionPreferences, DurableSessionState},
    session_envelope::encode_component_state,
};
use trogonai_harness_types::config::{EffortName, ReasoningEffort};
use trogonai_harness_types::{FinishReason, Message, ModelId, ProviderCompletion};
use trogonai_harness_types::{SessionId, UnixMillis};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, ToolStatus};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeSessionBackend, SessionBackend,
    StoreScope, run_terminal_with_state,
};

struct Disk {
    root: std::path::PathBuf,
    workspace: std::path::PathBuf,
    scope: StoreScope,
}
impl Disk {
    fn new() -> anyhow::Result<Self> {
        let root = support::temp_dir().join(format!(
            "trogonai-terminal-history-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("workspace"))?;
        let workspace = root.join("workspace").canonicalize()?;
        let scope = StoreScope::isolated(
            trogonai_harness_session::layout::WorkspaceRoot::new(&workspace.to_string_lossy())
                .expect("canonical workspace"),
        );
        Ok(Self { root, workspace, scope })
    }
    async fn backend(&self) -> anyhow::Result<Arc<NativeSessionBackend>> {
        native_image_disk::backend(&self.root, &self.workspace).await
    }
    fn state(
        &self,
        backend: Arc<NativeSessionBackend>,
        provider: Arc<dyn HostProviderBackend>,
        keys: &Keys,
        screen: &Screen,
        scope: StoreScope,
    ) -> HostState {
        let wasi = wasmtime_wasi::WasiCtx::builder()
            .env("HOME", "/home/trogonai")
            .env("TERM", "xterm-256color")
            .stdin(keys.clone())
            .stdout(screen.clone())
            .stderr(screen.clone())
            .build();
        let capabilities = NativeCapabilityOptions::default()
            .with_workspace_info(WorkspaceInfo {
                root: self.workspace.to_string_lossy().into_owned(),
                cwd: self.workspace.to_string_lossy().into_owned(),
                home: "/home/trogonai".into(),
                git_available: false,
                ephemeral: false,
                permission: CommandPermission::Prompt,
            })
            .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
        HostState::native_with_wasi(HostStores::in_memory().with_sessions(backend), capabilities, wasi)
            .with_store_scope(scope)
            .with_provider_service(support::host_provider_service(provider))
    }
}
impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct TerminalOrdinaryProvider {
    child: Arc<Mutex<Option<String>>>,
    child_calls: Arc<AtomicUsize>,
}
#[async_trait]
impl HostProviderBackend for TerminalOrdinaryProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let child_turn = request.messages.iter().any(|message| matches!(message, trogonai_harness_types::chat::Message::User { content, .. } if crate::support::runtime_note::without_note(content) == "ordinary child work"));
        let completion = if child_turn {
            self.child_calls.fetch_add(1, Ordering::SeqCst);
            ProviderCompletion {
                content: Some("ordinary child completed".into()),
                finish_reason: Some(FinishReason::Stop),
                ..Default::default()
            }
        } else {
            let result = |id: &str| {
                request.messages.iter().rev().find_map(|message| match message {
                    trogonai_harness_types::chat::Message::ToolResult {
                        tool_call_id, content, ..
                    } if tool_call_id.as_str() == id => Some(content.as_str()),
                    _ => None,
                })
            };
            let next = if let Some(waited) = result("ordinary-wait") {
                assert!(
                    waited.contains("ordinary child completed"),
                    "ordinary queued execution must finish: {waited}"
                );
                None
            } else if result("ordinary-send").is_some() {
                let child = self.child.lock().unwrap().clone().unwrap();
                Some((
                    "ordinary-wait",
                    serde_json::json!({"command":{"inspect":{"id":child,"sections":["status","messages"],"wait":{"until":"settled","timeout_ms":5000}}}}),
                ))
            } else if result("ordinary-configure").is_some() {
                let child = self.child.lock().unwrap().clone().unwrap();
                Some((
                    "ordinary-send",
                    serde_json::json!({"command":{"message":{"send":{"id":child,"content":"ordinary child work"}}}}),
                ))
            } else if let Some(created) = result("ordinary-create") {
                let created: serde_json::Value =
                    serde_json::from_str(crate::support::runtime_note::without_note(created))
                        .unwrap_or_else(|error| panic!("ordinary create outcome: {error}; {created:?}"));
                let child = created["child_id"]
                    .as_str()
                    .expect("admitted ordinary child")
                    .to_owned();
                *self.child.lock().unwrap() = Some(child.clone());
                Some((
                    "ordinary-configure",
                    serde_json::json!({"command":{"configure":{"id":child,"name":"reviewed-worker","permission_mode":"ask"}}}),
                ))
            } else {
                Some((
                    "ordinary-create",
                    serde_json::json!({"command":{"create":{"name":"worker","mode":"persistent"}}}),
                ))
            };
            match next {
                Some((id, args)) => ProviderCompletion {
                    tool_calls: vec![trogonai_harness_types::ToolCall::local(
                        trogonai_harness_types::ToolCallId::new(id).unwrap(),
                        trogonai_harness_types::ToolName::new("subagent").unwrap(),
                        args.to_string(),
                    )],
                    finish_reason: Some(FinishReason::ToolCalls),
                    ..Default::default()
                },
                None => ProviderCompletion {
                    content: Some("ordinary lifecycle completed".into()),
                    finish_reason: Some(FinishReason::Stop),
                    ..Default::default()
                },
            }
        };
        let mut completion = completion;
        completion.usage.input_tokens = Some(0);
        completion.usage.output_tokens = Some(0);
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_ordinary_child_lifecycle_preserves_one_parent_and_durable_history() -> anyhow::Result<()> {
    let first_admission = terminal_tools_ui::terminal_journey_permit().await;
    let artifact = terminal_artifact();
    let disk = Disk::new()?;
    let backend = disk.backend().await?;
    let child = Arc::new(Mutex::new(None));
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(TerminalOrdinaryProvider {
        child: child.clone(),
        child_calls: calls.clone(),
    });
    let keys = Keys::default();
    let screen = Screen::default();
    let state = disk.state(backend.clone(), provider, &keys, &screen, disk.scope.clone());
    let person = async {
        screen.wait_for(|t| t.contains('┃')).await?;
        keys.press(b"ordinary terminal parent\r");
        screen.wait_for(|t| t.contains("ordinary lifecycle completed")).await?;
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    let (run, person) = tokio::time::timeout(Duration::from_secs(40), async {
        tokio::join!(
            run_terminal_with_state(&artifact, state, Some(br#"{"model":"rust/test1"}"#.to_vec())),
            person
        )
    })
    .await
    .map_err(|_| anyhow::anyhow!("ordinary child timed out: {}", screen.text()))?;
    person.map_err(|e| anyhow::anyhow!("{e}: {}", screen.text()))?;
    run?;
    drop(first_admission);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "one actual ordinary child provider call"
    );
    let sessions = backend
        .session_list(&disk.scope)
        .await
        .map_err(|e| anyhow::anyhow!("sessions: {e:?}"))?;
    let child = child.lock().unwrap().clone().expect("created child");
    let parents: Vec<_> = sessions.iter().filter(|s| s.id != child).collect();
    assert_eq!(parents.len(), 1, "child facade must never open a second parent");
    let parent = trogonai_harness_types::SessionId::new(parents[0].id.clone())?;
    let loaded = backend
        .session_load(&disk.scope, parent.as_str().to_owned())
        .await
        .map_err(|error| anyhow::anyhow!("canonical parent history: {error:?}"))?
        .expect("listed parent");
    let text = String::from_utf8(loaded.value)?;
    let (text, _, _) = trogonai_harness_session::session_envelope::decode_session_envelope(&text);
    let durable = trogonai_harness_session::durable_state_codec::decode_state(&text, Default::default())?;
    assert_eq!(durable.history.turns().len(), 1, "one durable parent turn");
    let trogonai_harness_types::HistoryTurn::Assistant(turn) = &durable.history.turns()[0] else {
        panic!("ordinary parent must durably complete");
    };
    assert_eq!(turn.assistant, "ordinary lifecycle completed");
    assert_eq!(
        turn.execution.tool_steps.len(),
        4,
        "all ordinary lifecycle results persisted"
    );
    drop(backend);
    let _resume_admission = terminal_tools_ui::terminal_journey_permit().await;
    let keys = Keys::default();
    let screen = Screen::default();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let state = disk.state(
        disk.backend().await?,
        Arc::new(ResumeProvider(requests.clone())),
        &keys,
        &screen,
        disk.scope.new_session(),
    );
    state.admit_session_root(parent)?;
    let person = async {
        screen.wait_for(|t| t.contains('┃')).await?;
        keys.press(b"verify restored parent\r");
        screen.wait_for(|t| t.contains("TERMINAL_RESTORED_PARENT")).await?;
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    let (run, person) = tokio::time::timeout(Duration::from_secs(40), async {
        tokio::join!(
            run_terminal_with_state(
                &artifact,
                state,
                Some(br#"{"resume":"last","model":"rust/test1"}"#.to_vec())
            ),
            person
        )
    })
    .await
    .map_err(|_| anyhow::anyhow!("resume timed out: {}", screen.text()))?;
    person.map_err(|e| anyhow::anyhow!("{e}: {}", screen.text()))?;
    run?;
    assert_eq!(
        requests.lock().unwrap().len(),
        1,
        "resume must not replay provider or child work"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}
struct ResumeProvider(Arc<Mutex<Vec<ProviderRequest>>>);
#[async_trait]
impl HostProviderBackend for ResumeProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|e| ProviderError::Unauthorized(e.to_string()))?;
        assert_eq!(request.messages.iter().filter(|m|matches!(m,Message::Assistant {content:Some(content),..} if content=="ordinary lifecycle completed")).count(),1,"one durable parent completion: {:?}",request.messages);
        for id in [
            "ordinary-create",
            "ordinary-configure",
            "ordinary-send",
            "ordinary-wait",
        ] {
            assert_eq!(
                request
                    .messages
                    .iter()
                    .filter(|m| matches!(m,Message::ToolResult {tool_call_id,..} if tool_call_id.as_str()==id))
                    .count(),
                1,
                "one durable result for {id}"
            );
        }
        self.0.lock().unwrap().push(request);
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            ProviderCompletion {
                content: Some("TERMINAL_RESTORED_PARENT".into()),
                finish_reason: Some(FinishReason::Stop),
                ..Default::default()
            },
        )))])))
    }
}
struct ImageProvider(Arc<Mutex<Vec<ProviderRequest>>>);
#[async_trait]
impl HostProviderBackend for ImageProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("test/vision").unwrap()])
    }
    async fn model_catalog(&self) -> Result<Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>, ProviderError> {
        Ok(vec![trogonai_harness_gateway::model_catalog::CatalogEntry {
            id: ModelId::new("test/vision").unwrap(),
            name: None,
            model_type: "language".into(),
            released: 0,
            has_tool_use: true,
            has_reasoning: false,
            reasoning_efforts: vec![],
            supports_fast_mode: false,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            has_vision: true,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 100_000,
            max_tokens: 4096,
            web_search_price: None,
        }])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|e| ProviderError::Unauthorized(e.to_string()))?;
        assert!(
            request.tools.iter().any(|t| t.name.as_str() == "subagent"),
            "real child driver must be active"
        );
        let images: Vec<_> = request
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| match message {
                Message::User { images, .. } if !images.is_empty() => Some((index, images)),
                _ => None,
            })
            .collect();
        assert_eq!(images.len(), 1, "one current captured attachment");
        assert_eq!(
            request.images.for_message(images[0].0).len(),
            1,
            "captured pending image survives child admission checkpoint"
        );
        self.0.lock().unwrap().push(request);
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            ProviderCompletion {
                content: Some("TERMINAL_IMAGE_PRESERVED".into()),
                finish_reason: Some(FinishReason::Stop),
                ..Default::default()
            },
        )))])))
    }
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_child_admission_preserves_the_current_captured_image() -> anyhow::Result<()> {
    let _admission = terminal_tools_ui::terminal_journey_permit().await;
    let artifact = terminal_artifact();
    let disk = Disk::new()?;
    let image = trogonai_harness_text::base64::decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
    )?;
    std::fs::write(disk.workspace.join("picture.png"), image)?;
    let keys = Keys::default();
    let screen = Screen::default();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let state = disk.state(
        disk.backend().await?,
        Arc::new(ImageProvider(requests.clone())),
        &keys,
        &screen,
        disk.scope.clone(),
    );
    let person = async {
        screen.wait_for(|t| t.contains('┃')).await?;
        keys.press(b"/image picture.png\r");
        screen.wait_for(|t| t.contains("[Image #1]")).await?;
        std::fs::remove_file(disk.workspace.join("picture.png"))?;
        keys.press(b" describe this\r");
        screen.wait_for(|t| t.contains("TERMINAL_IMAGE_PRESERVED")).await?;
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    let (run, person) = tokio::time::timeout(Duration::from_secs(40), async {
        tokio::join!(
            run_terminal_with_state(&artifact, state, Some(br#"{"model":"test/vision"}"#.to_vec())),
            person
        )
    })
    .await
    .map_err(|_| anyhow::anyhow!("captured image timed out: {}", screen.text()))?;
    person.map_err(|e| anyhow::anyhow!("{e}: {}", screen.text()))?;
    run?;
    assert_eq!(requests.lock().unwrap().len(), 1);
    Ok(())
}

struct CapturedPolicyProvider(Arc<Mutex<Vec<ProviderRequest>>>);
#[async_trait]
impl HostProviderBackend for CapturedPolicyProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("test/policy").unwrap()])
    }
    async fn model_catalog(&self) -> Result<Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>, ProviderError> {
        Ok(vec![trogonai_harness_gateway::model_catalog::CatalogEntry {
            id: ModelId::new("test/policy").unwrap(),
            name: None,
            model_type: "language".into(),
            released: 0,
            has_tool_use: true,
            has_reasoning: true,
            reasoning_efforts: vec![ReasoningEffort::Named(EffortName::new("high").unwrap())],
            supports_fast_mode: true,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            has_vision: false,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 100_000,
            max_tokens: 4096,
            web_search_price: None,
        }])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|e| ProviderError::Unauthorized(e.to_string()))?;
        assert_eq!(request.model.as_str(), "test/policy");
        assert_eq!(
            request
                .options
                .provider
                .reasoning
                .as_ref()
                .map(|effort| effort.as_str()),
            Some("high"),
            "every parent/child request uses the canonical captured effort"
        );
        assert!(
            request.options.provider.fast,
            "every parent/child request uses the canonical captured fast preference"
        );
        let mut requests = self.0.lock().unwrap();
        requests.push(request);
        let completion = match requests.len() {
            1 => ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new("captured-child").unwrap(),
                    ToolName::new("subagent").unwrap(),
                    serde_json::json!({"request":{"action":"run","task":"Return CAPTURED_POLICY_CHILD"}}).to_string(),
                )],
                finish_reason: Some(FinishReason::ToolCalls),
                ..Default::default()
            },
            2 => {
                assert!(!requests[1].messages.iter().any(|message|matches!(message,Message::ToolResult {tool_call_id,..} if tool_call_id.as_str()=="captured-child")),"captured policy must admit the actual child, not a failed continuation: {:?}",requests[1].messages);
                ProviderCompletion {
                    content: Some("CAPTURED_POLICY_CHILD".into()),
                    finish_reason: Some(FinishReason::Stop),
                    ..Default::default()
                }
            }
            3 => {
                assert_eq!(requests[2].messages.iter().filter(|message|matches!(message,Message::ToolResult {tool_call_id,content,status,..} if tool_call_id.as_str()=="captured-child" && content.contains("CAPTURED_POLICY_CHILD") && *status==ToolStatus::Success)).count(),1,"one admitted child completion");
                ProviderCompletion {
                    content: Some("CAPTURED_POLICY_PARENT".into()),
                    finish_reason: Some(FinishReason::Stop),
                    ..Default::default()
                }
            }
            count => panic!("duplicate captured-policy provider work: {count}"),
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_child_uses_the_canonical_nondefault_effort_and_fast_after_resume() -> anyhow::Result<()> {
    let _admission = terminal_tools_ui::terminal_journey_permit().await;
    let artifact = terminal_artifact();
    let disk = Disk::new()?;
    let backend = disk.backend().await?;
    let id = SessionId::new("captured-policy-parent")?;
    let mut preferences = DurableSessionPreferences::new(ModelId::new("test/policy")?);
    preferences.effort = ReasoningEffort::Named(EffortName::new("high")?);
    preferences.fast_mode = true;
    let seed = DurableSessionState::new(
        id.clone(),
        trogonai_harness_session::layout::WorkspaceRoot::new(&disk.workspace.to_string_lossy()).unwrap(),
        UnixMillis::new(1),
        preferences,
    );
    backend
        .session_commit(
            &disk.scope,
            id.as_str().to_owned(),
            encode_component_state(&seed)?.into_bytes(),
            None,
        )
        .await
        .map_err(|e| anyhow::anyhow!("canonical preference seed: {e:?}"))?;
    let keys = Keys::default();
    let screen = Screen::default();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let state = disk.state(
        backend,
        Arc::new(CapturedPolicyProvider(requests.clone())),
        &keys,
        &screen,
        disk.scope.new_session(),
    );
    state.admit_session_root(id)?;
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"delegate captured policy\r");
        screen.wait_for(|text| text.contains("CAPTURED_POLICY_PARENT")).await?;
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    let (run, person) = tokio::time::timeout(Duration::from_secs(40), async {
        tokio::join!(
            run_terminal_with_state(
                &artifact,
                state,
                Some(br#"{"resume":"last","model":"test/policy"}"#.to_vec())
            ),
            person
        )
    })
    .await
    .map_err(|_| anyhow::anyhow!("captured policy timed out: {}", screen.text()))?;
    person.map_err(|e| anyhow::anyhow!("{e}: {}", screen.text()))?;
    run?;
    assert_eq!(requests.lock().unwrap().len(), 3);
    Ok(())
}
