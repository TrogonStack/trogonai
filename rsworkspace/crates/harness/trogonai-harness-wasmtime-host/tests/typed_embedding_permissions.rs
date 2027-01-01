//! Guest-driven permission responses and cancellation over a live typed stream.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
#[cfg(unix)]
use trogonai_harness_host_native::contract_checker::ContractCheckerComponent;
#[cfg(unix)]
use trogonai_harness_types::contract::TaskContract;
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{
    config_store, host_tools, prompt_history, result_store, session_store, workspace,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai_tool::types as tool_types;
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Disposition, Observation, PermissionChoice, SessionEvent, TurnOutcome,
};
use trogonai_harness_wasmtime_host::{
    Capability, HostPolicy, HostProviderBackend, HostState, embed, embed_linker, engine, store,
};
#[cfg(unix)]
use trogonai_harness_wasmtime_host::{NativeCapabilityOptions, NativeHostPolicy};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, Source, StreamConsumer, StreamResult};

const OPEN: &[u8] = br#"{"defaultModel":"rust/test1"}"#;

fn admit(admission: &dyn ProviderAdmission) -> Result<(), ProviderError> {
    admission
        .admit()
        .map_err(|error| ProviderError::Unauthorized(error.to_string()))
}

fn test_model() -> Result<Vec<ModelId>, ProviderError> {
    Ok(vec![ModelId::new("rust/test1").expect("model")])
}

fn component() -> &'static (wasmtime::Engine, Component) {
    static COMPONENT: OnceLock<(wasmtime::Engine, Component)> = OnceLock::new();
    COMPONENT.get_or_init(|| {
        let path = support::required_component("trogonai-embed.wasm");
        let engine = engine().expect("async component engine");
        let component = Component::from_file(&engine, path).expect("valid embedding component");
        (engine, component)
    })
}

struct ToolHost(Arc<AtomicUsize>);

impl HostPolicy for ToolHost {
    fn workspace_info(&self) -> Result<Option<workspace::WorkspaceInfo>, workspace::WorkspaceError> {
        Ok(Some(workspace::WorkspaceInfo {
            root: "/workspace".to_owned(),
            cwd: "/workspace".to_owned(),
            home: "/home/test".to_owned(),
            git_available: false,
            ephemeral: true,
            permission: workspace::CommandPermission::Prompt,
        }))
    }

    fn config_access(&self) -> Result<(), config_store::ConfigError> {
        Ok(())
    }
    fn session_access(&self) -> Result<(), session_store::SessionError> {
        Ok(())
    }
    fn history_access(&self) -> Result<(), prompt_history::HistoryError> {
        Ok(())
    }
    fn result_store_access(&self) -> Result<(), result_store::ResultStoreError> {
        Ok(())
    }

    fn list_tools(&self) -> Result<Vec<host_tools::Definition>, host_tools::ToolError> {
        Ok(vec![host_tools::Definition {
            name: "record_change".to_owned(),
            description: "Record a value after approval".to_owned(),
            input_schema_json: r#"{"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}"#
                .to_owned(),
            risk: tool_types::Risk::Reversible,
            approval_policy: tool_types::ApprovalPolicy::Standard,
            permission_target: tool_types::PermissionTarget::ToolName,
            requires_approval: true,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: None,
            advertised: false,
            guidance: None,
            presentation: tool_types::Presentation {
                activity: tool_types::ActivityKind::Write,
                action_label: "Recording".to_owned(),
                completed_action_label: "Recorded".to_owned(),
                label_arg_kind: tool_types::LabelArgKind::None,
                label_arg_default: String::new(),
            },
            file_mutation: None,
        }])
    }

    fn call_tool(&self, request: host_tools::ToolCall) -> Result<host_tools::ToolResult, host_tools::ToolError> {
        assert_eq!(request.name, "record_change");
        assert_eq!(request.input_json, r#"{"value":"unmodified arguments"}"#);
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(host_tools::ToolResult {
            call_id: request.id,
            is_error: false,
            content: vec![host_tools::RichContent::Text("recorded".to_owned())],
            spill: None,
            touched_paths: Vec::new(),
            coverage: None,
            read: None,
            usage: None,
            metadata: Vec::new(),
        })
    }
}

struct Provider {
    requests: Arc<AtomicUsize>,
    steering_deliveries: Arc<AtomicUsize>,
    /// Every model request, in order, after the host converted it back.
    sent: Arc<Mutex<Vec<ProviderRequest>>>,
}

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        test_model()
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admit(admission)?;
        // Auto mode puts the call to the reviewer through this same provider.
        // A cautious verdict leaves it for the person, as these tests expect,
        // and the review is not one of the turns they count.
        if crate::support::automatic_review::is_review(&request) {
            return Ok(crate::support::automatic_review::cautious_verdict());
        }
        let text = request
            .messages
            .iter()
            .filter_map(trogonai_harness_types::chat::Message::content)
            .collect::<String>();
        self.steering_deliveries
            .fetch_add(text.matches("focus on verification").count(), Ordering::SeqCst);
        self.sent.lock().expect("request log").push(request);
        if self.requests.fetch_add(1, Ordering::SeqCst) == 0 {
            let call = ToolCall::local(
                ToolCallId::new("call_approval").expect("call id"),
                ToolName::new("record_change").expect("tool name"),
                r#"{"value":"unmodified arguments"}"#.to_owned(),
            );
            let id = call.id.clone();
            let name = call.name.clone();
            return Ok(Box::pin(futures_util::stream::iter([
                Ok(StreamEvent::ToolCallStarted { id, name }),
                Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    tool_calls: vec![call],
                    finish_reason: Some(FinishReason::ToolCalls),
                    ..ProviderCompletion::default()
                }))),
            ])));
        }
        Ok(Box::pin(futures_util::stream::iter([
            Ok(StreamEvent::Content("recording complete".to_owned())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some("recording complete".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            }))),
        ])))
    }
}

struct Forward(tokio::sync::mpsc::UnboundedSender<SessionEvent>);

impl StreamConsumer<HostState> for Forward {
    type Item = SessionEvent;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, SessionEvent>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(64);
        source.read(store, &mut buffer)?;
        for event in buffer {
            if self.0.send(event).is_err() {
                return Poll::Ready(Ok(StreamResult::Dropped));
            }
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

async fn permission_turn(cancel: bool) -> anyhow::Result<()> {
    let (engine, component) = component();
    let executions = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let steering_deliveries = Arc::new(AtomicUsize::new(0));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let host = HostState::with_policy(ToolHost(Arc::clone(&executions)))
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::PromptHistory,
            Capability::SessionStore,
            Capability::ResultStore,
            Capability::ToolCatalog,
            Capability::ToolCall,
            Capability::WorkspaceInfo,
        ])
        .with_provider_service(support::host_provider_service(Arc::new(Provider {
            requests: Arc::clone(&requests),
            steering_deliveries: Arc::clone(&steering_deliveries),
            sent: Arc::clone(&sent),
        })));
    let mut store = store(engine, host);
    let instance = embed::Embed::instantiate_async(&mut store, component, &embed_linker(engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "turn".to_owned(),
                    "record a value".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    let stream = store
        .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
        .await??
        .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    stream.pipe(&mut store, Forward(send))?;
    let events = tokio::time::timeout(
        support::HANG_GUARD,
        store.run_concurrent(async |accessor| {
            let mut all = Vec::new();
            let mut answered = false;
            let mut asked = None;
            while let Some(event) = receive.recv().await {
                if let Observation::PermissionRequested(permission) = &event.event {
                    assert!(!answered, "the pending call asks only once");
                    answered = true;
                    asked = Some(permission.request_id);
                    assert_eq!(permission.call_id, "call_approval");
                    assert_eq!(permission.tool_name, "record_change");
                    assert_eq!(permission.arguments_json, r#"{"value":"unmodified arguments"}"#);
                    assert_eq!(executions.load(Ordering::SeqCst), 0);
                    let status = agent
                        .session()
                        .call_command_status(accessor, session, "turn".to_owned())
                        .await?;
                    assert_eq!(
                        status.disposition,
                        Disposition::Pending,
                        "permission reaches the live stream before turn completion"
                    );
                    if cancel {
                        let result = agent
                            .session()
                            .call_cancel(accessor, session, "cancel".to_owned())
                            .await?;
                        assert_eq!(result.disposition, Disposition::Accepted);
                    } else {
                        for _ in 0..2 {
                            let steer = agent
                                .session()
                                .call_steer(
                                    accessor,
                                    session,
                                    "guidance".to_owned(),
                                    "focus on verification".to_owned(),
                                    Vec::new(),
                                )
                                .await?;
                            assert_eq!(steer.disposition, Disposition::Accepted);
                        }
                        let unrelated = agent
                            .session()
                            .call_respond_permission(
                                accessor,
                                session,
                                "unrelated".to_owned(),
                                permission.request_id + 1,
                                PermissionChoice::AllowOnce,
                            )
                            .await?;
                        assert_eq!(unrelated.disposition, Disposition::Rejected);
                        let result = agent
                            .session()
                            .call_respond_permission(
                                accessor,
                                session,
                                "allow".to_owned(),
                                permission.request_id,
                                PermissionChoice::AllowOnce,
                            )
                            .await?;
                        assert_eq!(result.disposition, Disposition::Accepted);
                        let retry = agent
                            .session()
                            .call_respond_permission(
                                accessor,
                                session,
                                "allow".to_owned(),
                                permission.request_id,
                                PermissionChoice::AllowOnce,
                            )
                            .await?;
                        assert_eq!(retry.disposition, Disposition::Accepted);
                    }
                }
                all.push(event);
            }
            anyhow::ensure!(
                answered,
                "a host mutation must ask for permission; provider requests: {}; events: {all:?}",
                requests.load(Ordering::SeqCst)
            );
            if cancel {
                // Stale authority: a grant that arrives after the turn it was
                // asked for has ended is refused and runs nothing.
                let late = agent
                    .session()
                    .call_respond_permission(
                        accessor,
                        session,
                        "late-allow".to_owned(),
                        asked.expect("a permission was asked"),
                        PermissionChoice::AllowOnce,
                    )
                    .await?;
                assert_eq!(late.disposition, Disposition::Rejected, "{late:?}");
            }
            Ok::<_, anyhow::Error>(all)
        }),
    )
    .await???;
    assert_eq!(
        executions.load(Ordering::SeqCst),
        usize::from(!cancel),
        "observed tool lifecycle: {events:?}"
    );
    assert_eq!(steering_deliveries.load(Ordering::SeqCst), usize::from(!cancel));
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq, index as u64 + 1);
    }
    let expected = if cancel {
        TurnOutcome::Interrupted
    } else {
        TurnOutcome::Completed
    };
    assert!(
        matches!(events.last().map(|event| &event.event), Some(Observation::TurnFinished(outcome)) if *outcome == expected)
    );
    // The host's descriptor reaches the model exactly as the host declared
    // it, and the host's result is what the model reads back.
    let sent = sent.lock().expect("request log").clone();
    assert_eq!(sent.len(), if cancel { 1 } else { 2 }, "{sent:?}");
    let advertised = sent[0]
        .tools
        .iter()
        .find(|tool| tool.name.as_str() == "record_change")
        .unwrap_or_else(|| panic!("record_change was not advertised: {:?}", sent[0].tools));
    assert_eq!(advertised.description, "Record a value after approval");
    assert_eq!(
        advertised.input_schema,
        serde_json::json!({"type":"object","properties":{"value":{"type":"string"}},"required":["value"]})
    );
    if !cancel {
        let fed_back = sent[1]
            .messages
            .iter()
            .find(|message| message.tool_call_id().is_some_and(|id| id.as_str() == "call_approval"))
            .unwrap_or_else(|| panic!("the host result was not fed back: {:?}", sent[1].messages));
        assert_eq!(fed_back.content(), Some("recorded"));
    }
    session.resource_drop_async(&mut store).await?;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn live_permission_response_executes_the_host_tool_once() -> anyhow::Result<()> {
    permission_turn(false).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn cancellation_releases_the_pending_permission_without_execution() -> anyhow::Result<()> {
    permission_turn(true).await
}

#[cfg(unix)]
#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built embedding and contract checker components"
)]
#[tokio::test]
async fn cancelling_a_turn_reaps_the_pending_contract_check() -> anyhow::Result<()> {
    let (engine, component) = component();
    let directory = tempfile::tempdir_in(support::temp_dir())?;
    let root = directory.path().to_string_lossy().into_owned();
    let info = workspace::WorkspaceInfo {
        root: root.clone(),
        cwd: root,
        home: String::new(),
        git_available: false,
        ephemeral: true,
        permission: workspace::CommandPermission::Prompt,
    };
    let capabilities = NativeCapabilityOptions::default().with_workspace_info(info);
    let checker = ContractCheckerComponent::from_file(&support::required_component("trogonai-contract-checker.wasm"))?;
    let mut host = HostState::with_policy(NativeHostPolicy::new(capabilities))
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::PromptHistory,
            Capability::SessionStore,
            Capability::ResultStore,
            Capability::WorkspaceInfo,
        ])
        .with_provider_service(support::host_provider_service(Arc::new(Provider {
            requests: Arc::new(AtomicUsize::new(1)),
            steering_deliveries: Arc::default(),
            sent: Arc::default(),
        })))
        .with_contract_checker_component(checker);
    let contract = TaskContract::from_json(
        r#"{
        "id":"cancel", "goal":"Check the workspace", "max_attempts":1,
        "checks":[{"id":"held","run":["sh","-c","echo $$ > checking.pid; exec sleep 60"],"timeout_secs":90}]
    }"#,
    )?;
    host.bind_host_contract(contract).await?;
    let mut store = store(engine, host);
    let instance = embed::Embed::instantiate_async(&mut store, component, &embed_linker(engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(accessor, session, "turn".to_owned(), "finish".to_owned(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    let stream = store
        .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
        .await??
        .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    stream.pipe(&mut store, Forward(send))?;
    let marker = directory.path().join("checking.pid");
    let pid = tokio::time::timeout(
        support::HANG_GUARD,
        store.run_concurrent(async |_| {
            loop {
                if let Some(pid) = std::fs::read_to_string(&marker)
                    .ok()
                    .and_then(|line| line.trim().parse().ok())
                    .and_then(rustix::process::Pid::from_raw)
                {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("contract command did not start"))??;
    assert!(rustix::process::test_kill_process(pid).is_ok());
    tokio::time::timeout(
        Duration::from_secs(5),
        store.run_concurrent(async |accessor| {
            let result = agent
                .session()
                .call_cancel(accessor, session, "cancel".to_owned())
                .await?;
            assert_eq!(result.disposition, Disposition::Accepted);
            loop {
                let event = receive.recv().await.expect("terminal event");
                if let Observation::TurnFinished(outcome) = event.event {
                    assert!(matches!(outcome, TurnOutcome::Interrupted));
                    break;
                }
            }
            while rustix::process::test_kill_process(pid) != Err(rustix::io::Errno::SRCH) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<(), anyhow::Error>(())
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("cancel did not interrupt and reap the pending contract check"))???;
    session.resource_drop_async(&mut store).await?;
    Ok(())
}

struct StalledProvider {
    started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    dropped: Arc<AtomicUsize>,
}

/// Yields any queued events, then parks and counts its own drop.
struct ParkedStream {
    pending: VecDeque<Result<StreamEvent, ProviderError>>,
    started: Option<tokio::sync::oneshot::Sender<()>>,
    dropped: Arc<AtomicUsize>,
}

impl futures_util::Stream for ParkedStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some(item) = this.pending.pop_front() {
            return Poll::Ready(Some(item));
        }
        if let Some(started) = this.started.take() {
            let _ = started.send(());
        }
        Poll::Pending
    }
}

impl Drop for ParkedStream {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl HostProviderBackend for StalledProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        test_model()
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admit(admission)?;
        Ok(Box::pin(ParkedStream {
            pending: VecDeque::new(),
            started: self.started.lock().expect("start signal").take(),
            dropped: Arc::clone(&self.dropped),
        }))
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn dropping_session_aborts_a_provider_request_that_never_responds() -> anyhow::Result<()> {
    let (engine, component) = component();
    let (started, waiting) = tokio::sync::oneshot::channel();
    let dropped = Arc::new(AtomicUsize::new(0));
    let host =
        HostState::in_memory().with_provider_service(support::host_provider_service(Arc::new(StalledProvider {
            started: Mutex::new(Some(started)),
            dropped: Arc::clone(&dropped),
        })));
    let mut store = store(engine, host);
    let instance = embed::Embed::instantiate_async(&mut store, component, &embed_linker(engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(accessor, session, "turn".to_owned(), "hello".to_owned(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    tokio::time::timeout(support::HANG_GUARD, store.run_concurrent(async |_| waiting.await)).await???;
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    session.resource_drop_async(&mut store).await?;
    tokio::time::timeout(
        support::HANG_GUARD,
        store.run_concurrent(async |_| {
            while dropped.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await??;
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    Ok(())
}

/// A provider that emits one text delta and then parks until the guest drops it.
struct MidStreamProvider {
    mid_stream: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    dropped: Arc<AtomicUsize>,
}

#[async_trait]
impl HostProviderBackend for MidStreamProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        test_model()
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admit(admission)?;
        let mut pending = VecDeque::new();
        pending.push_back(Ok(StreamEvent::Content("the first words".to_owned())));
        Ok(Box::pin(ParkedStream {
            pending,
            started: self.mid_stream.lock().expect("mid-stream signal").take(),
            dropped: Arc::clone(&self.dropped),
        }))
    }
}

/// A cancel wakes a turn parked on the provider body and drops the response
/// without waiting for another network event.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn cancelling_a_turn_mid_stream_lets_go_of_the_provider_response() -> anyhow::Result<()> {
    let (engine, component) = component();
    let (mid_stream, reached) = tokio::sync::oneshot::channel();
    let dropped = Arc::new(AtomicUsize::new(0));
    let host =
        HostState::in_memory().with_provider_service(support::host_provider_service(Arc::new(MidStreamProvider {
            mid_stream: Mutex::new(Some(mid_stream)),
            dropped: Arc::clone(&dropped),
        })));
    let mut store = store(engine, host);
    let instance = embed::Embed::instantiate_async(&mut store, component, &embed_linker(engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(accessor, session, "turn".to_owned(), "hello".to_owned(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    let stream = store
        .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
        .await??
        .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    stream.pipe(&mut store, Forward(send))?;

    // The guest has read the first delta and is waiting on the body for more.
    let result = tokio::time::timeout(
        support::HANG_GUARD,
        store.run_concurrent(async |accessor| {
            reached.await?;
            assert_eq!(dropped.load(Ordering::SeqCst), 0);
            agent
                .session()
                .call_cancel(accessor, session, "cancel".to_owned())
                .await
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("provider body was not parked before cancellation"))???;
    assert_eq!(result.disposition, Disposition::Accepted);

    let events = tokio::time::timeout(
        support::HANG_GUARD,
        store.run_concurrent(async |_| {
            let mut all = Vec::new();
            while let Some(event) = receive.recv().await {
                let finished = matches!(event.event, Observation::TurnFinished(_));
                all.push(event);
                if finished {
                    break;
                }
            }
            all
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("cancelled turn did not publish its terminal event"))??;
    assert!(
        matches!(
            events.last().map(|event| &event.event),
            Some(Observation::TurnFinished(TurnOutcome::Interrupted))
        ),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            &event.event,
            Observation::TextChunk(chunk) if chunk.text == "the first words"
        )),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|event| matches!(
            &event.event,
            Observation::TextChunk(chunk) if chunk.text.contains("nobody")
        )),
        "{events:?}"
    );
    tokio::time::timeout(
        support::HANG_GUARD,
        store.run_concurrent(async |_| {
            while dropped.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await
    .map_err(|_| anyhow::anyhow!("cancelled provider response was not dropped"))??;
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    session.resource_drop_async(&mut store).await?;
    Ok(())
}

/// Host shutdown in the middle of a turn: the store goes away while the
/// provider body is parked, and the body goes with it. Nothing is left waiting
/// on a guest that no longer exists.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn dropping_the_store_mid_turn_releases_the_parked_provider_response() -> anyhow::Result<()> {
    let (engine, component) = component();
    let (mid_stream, reached) = tokio::sync::oneshot::channel();
    let dropped = Arc::new(AtomicUsize::new(0));
    let host =
        HostState::in_memory().with_provider_service(support::host_provider_service(Arc::new(MidStreamProvider {
            mid_stream: Mutex::new(Some(mid_stream)),
            dropped: Arc::clone(&dropped),
        })));
    let mut store = store(engine, host);
    let instance = embed::Embed::instantiate_async(&mut store, component, &embed_linker(engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(accessor, session, "turn".to_owned(), "hello".to_owned(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);

    // The guest has read the first delta and is waiting on the body for more.
    tokio::time::timeout(support::HANG_GUARD, store.run_concurrent(async |_| reached.await)).await???;
    assert_eq!(dropped.load(Ordering::SeqCst), 0);

    drop(store);
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        1,
        "the parked stream went with the store"
    );
    Ok(())
}
