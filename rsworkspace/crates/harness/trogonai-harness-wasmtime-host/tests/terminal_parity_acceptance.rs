//! Terminal-profile child execution through the built production guest.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]
#[path = "support/native_image_disk.rs"]
mod native_image_disk;
mod support;
#[path = "support/terminal_parity_children.rs"]
mod terminal_parity_children_tests;
#[path = "support/terminal_parity_history.rs"]
mod terminal_parity_history_tests;
#[path = "support/terminal_parity_policy.rs"]
mod terminal_parity_policy;
#[path = "support/terminal_parity_roles.rs"]
mod terminal_parity_roles_tests;
#[path = "support/terminal_tools_ui.rs"]
mod terminal_tools_ui;

use async_trait::async_trait;
use futures_util::stream;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use terminal_tools_ui::{Keys, Screen, ScriptedTerminal};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_types::{
    FinishReason, Message, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, StoreScope, run_terminal_with_state,
};

struct ChildProvider(Arc<Mutex<Vec<ProviderRequest>>>, std::path::PathBuf);
#[async_trait]
impl HostProviderBackend for ChildProvider {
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
        let mut requests = self.0.lock().unwrap();
        requests.push(request);
        let completion = match requests.len() {
            1 => ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new("terminal-child").unwrap(),
                    ToolName::new("subagent").unwrap(),
                    serde_json::json!({"request":{"action":"run","task":"Return TERMINAL_CHILD_DONE"}}).to_string(),
                )],
                finish_reason: Some(FinishReason::ToolCalls),
                ..Default::default()
            },
            2 => {
                if requests[1].messages.iter().any(|message|matches!(message,Message::ToolResult {tool_call_id,..} if tool_call_id.as_str()=="terminal-child")) {
                    dump_synthetic_state(&self.1);
                }
                assert!(!requests[1].messages.iter().any(|message| matches!(message, Message::ToolResult { tool_call_id, content, .. } if tool_call_id.as_str() == "terminal-child" && content.contains("Unsupported"))), "built terminal must execute the child before parent continuation");
                assert!(
                    requests[0].tools.iter().any(|tool| tool.name.as_str() == "subagent"),
                    "terminal child support must be registered and advertised"
                );
                assert!(!requests[1].messages.iter().any(|message|matches!(message,Message::ToolResult {tool_call_id,..} if tool_call_id.as_str()=="terminal-child")), "second provider request must be the child, not a failed parent continuation: {:?}", requests[1].messages);
                ProviderCompletion {
                    content: Some("TERMINAL_CHILD_DONE".into()),
                    finish_reason: Some(FinishReason::Stop),
                    ..Default::default()
                }
            }
            3 => {
                assert!(requests[2].messages.iter().any(|message| matches!(message, Message::ToolResult { tool_call_id, content, status, .. } if tool_call_id.as_str() == "terminal-child" && content.contains("TERMINAL_CHILD_DONE") && *status == ToolStatus::Success)), "parent receives the completed child's real result exactly once");
                ProviderCompletion {
                    content: Some("TERMINAL_PARENT_DONE".into()),
                    finish_reason: Some(FinishReason::Stop),
                    ..Default::default()
                }
            }
            count => panic!("duplicate child or parent provider work: {count}"),
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }
}

struct RetryProvider {
    inner: ChildProvider,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
    failed: std::sync::atomic::AtomicBool,
}
#[async_trait]
impl HostProviderBackend for RetryProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.inner.models().await
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if request.messages.iter().any(|message| matches!(message, Message::ToolResult { tool_call_id, status: ToolStatus::Success, .. } if tool_call_id.as_str() == "terminal-child")) && !self.failed.swap(true, Ordering::SeqCst) {
            admission.admit().map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
            return Err(ProviderError::Upstream { status: 503, message: "synthetic parent continuation retry".into() });
        }
        self.inner.stream_admitted(request, admission).await
    }
}

struct ParkedChild(Arc<std::sync::atomic::AtomicUsize>);
impl futures_util::Stream for ParkedChild {
    type Item = Result<StreamEvent, ProviderError>;
    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Pending
    }
}
impl Drop for ParkedChild {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
struct ParkProvider {
    inner: ChildProvider,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
    dropped: Arc<std::sync::atomic::AtomicUsize>,
}
#[async_trait]
impl HostProviderBackend for ParkProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.inner.models().await
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        let attempt = self.attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        match attempt {
            1 => self.inner.stream_admitted(request, admission).await,
            2 => {
                admission
                    .admit()
                    .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
                assert!(!request.messages.iter().any(|message| matches!(message, Message::ToolResult { tool_call_id, .. } if tool_call_id.as_str() == "terminal-child")), "actual parked child, no failed continuation");
                Ok(Box::pin(ParkedChild(self.dropped.clone())))
            }
            count => panic!("cancelled child duplicated provider work: {count}"),
        }
    }
}

#[derive(Clone, Copy)]
enum ChildJourney {
    Complete,
    Retry,
    PartialInputCancel,
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_completes_a_child_before_continuing_its_parent() -> anyhow::Result<()> {
    child_journey(ChildJourney::Complete).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_retries_parent_provider_without_reexecuting_its_completed_child() -> anyhow::Result<()> {
    child_journey(ChildJourney::Retry).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_accepts_partial_input_and_cancels_a_pending_child_provider() -> anyhow::Result<()> {
    child_journey(ChildJourney::PartialInputCancel).await
}

async fn child_journey(scenario: ChildJourney) -> anyhow::Result<()> {
    let _admission = terminal_tools_ui::terminal_journey_permit().await;
    let retry = matches!(scenario, ChildJourney::Retry);
    let partial = matches!(scenario, ChildJourney::PartialInputCancel);
    let artifact = terminal_artifact();
    let root = support::temp_dir().join(format!(
        "trogonai-terminal-parity-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("workspace"))?;
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let workspace = root.join("workspace").canonicalize()?;
    let backend = native_image_disk::backend(&root, &workspace).await?;
    let keys = Keys::default();
    let screen = Screen::default();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ChildProvider(requests.clone(), root.clone());
    let provider: Arc<dyn HostProviderBackend> = if partial {
        Arc::new(ParkProvider {
            inner: provider,
            attempts: attempts.clone(),
            dropped: dropped.clone(),
        })
    } else if retry {
        Arc::new(RetryProvider {
            inner: provider,
            attempts: attempts.clone(),
            failed: std::sync::atomic::AtomicBool::new(false),
        })
    } else {
        Arc::new(provider)
    };
    let wasi = wasmtime_wasi::WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities = NativeCapabilityOptions::default()
        .with_tool_roles(support::file_tool_roles(&workspace).await?)
        .with_workspace_info(WorkspaceInfo {
            root: workspace.to_string_lossy().into_owned(),
            cwd: workspace.to_string_lossy().into_owned(),
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: false,
            permission: CommandPermission::Prompt,
        })
        .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let state = HostState::native_with_wasi(HostStores::in_memory().with_sessions(backend), capabilities, wasi)
        .with_store_scope(StoreScope::isolated(
            trogonai_harness_session::layout::WorkspaceRoot::new(&workspace.to_string_lossy()).unwrap(),
        ))
        .with_provider_service(support::host_provider_service(provider));
    let run = run_terminal_with_state(&artifact, state, None);
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/model rust/test1\r");
        screen.wait_for(|text| text.contains("model: rust/test1")).await?;
        keys.press(b"delegate the terminal child\r");
        if partial {
            screen
                .wait_for(|_| attempts.load(std::sync::atomic::Ordering::SeqCst) == 2)
                .await?;
            keys.press(b"partial-draft");
            screen.wait_for(|text| text.contains("partial-draft")).await?;
            assert_eq!(
                attempts.load(std::sync::atomic::Ordering::SeqCst),
                2,
                "typing cannot start another provider call"
            );
            keys.press(&[3, 3]);
            screen.wait_for(|text| text.contains("cancelled")).await?;
            // "cancelled" can paint before the child's provider stream is
            // dropped, so wait for the drop instead of reading the counter
            // at that instant. The end of the test still checks exactly one.
            screen
                .wait_for(|_| dropped.load(std::sync::atomic::Ordering::SeqCst) >= 1)
                .await
                .map_err(|_| anyhow::anyhow!("cancellation drops the actual pending child provider stream"))?;
            keys.press(&[21]);
        } else {
            screen.wait_for(|text| text.contains("TERMINAL_PARENT_DONE")).await?;
        }
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    let (ran, person) = tokio::time::timeout(crate::support::HANG_GUARD, async { tokio::join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("terminal child timed out: {}", screen.text()))?;
    person.map_err(|error| anyhow::anyhow!("{error}: {}", screen.text()))?;
    ran?;
    assert_eq!(requests.lock().unwrap().len(), if partial { 1 } else { 3 });
    if partial {
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
    if retry {
        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            4,
            "one failed parent continuation and one retry, with no repeated child work"
        );
    }
    Ok(())
}

fn terminal_artifact() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("TROGONAI_AGENT_TERMINAL_PARITY_ARTIFACT") {
        let path = std::path::PathBuf::from(path);
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap();
        support::verify_provenance_at(&path, "trogonai-term.wasm", root);
        path
    } else {
        support::required_component("trogonai-term.wasm").expect("built terminal required")
    }
}

fn dump_synthetic_state(root: &std::path::Path) {
    fn visit(root: &std::path::Path, path: &std::path::Path) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(root, &path);
            } else if entry.metadata().is_ok_and(|m| m.len() <= 64 * 1024)
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                eprintln!(
                    "synthetic canonical fixture {}: {text}",
                    path.strip_prefix(root).unwrap().display()
                );
            }
        }
    }
    visit(root, root);
}
