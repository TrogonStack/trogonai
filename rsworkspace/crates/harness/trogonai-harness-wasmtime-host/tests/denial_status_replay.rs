//! Actual guest denials persist through the canonical disk adapter and ACP reopen.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/native_image_disk.rs"]
mod native_image_disk;
#[allow(dead_code)]
#[path = "support/wasm_restart_disk.rs"]
mod restart_disk;
mod support;

use async_trait::async_trait;
use restart_disk::Disk;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use trogonai_harness_contracts::failure::PermissionDenied;
use trogonai_harness_contracts::permission::DenialReason;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_types::{
    FinishReason, Message, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    CommandResult, Disposition, Observation, PermissionChoice, SessionEvent, ToolOutcome, TurnOutcome,
};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeToolRoles, SessionBackend,
    ToolComponentPath, embed, embed_linker, engine, store,
};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, ResourceAny, Source, StreamConsumer, StreamResult};

const PRIVATE_CONTENT: &str = "withheld fixture file body";

struct Provider {
    issue_calls: bool,
    calls: AtomicUsize,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl Provider {
    fn new(issue_calls: bool) -> Arc<Self> {
        Arc::new(Self {
            issue_calls,
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl HostProviderBackend for Provider {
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
        self.requests.lock().unwrap().push(request);
        let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
        let completion = if self.issue_calls && first {
            let calls = [
                ("denied-read-a", "read_file", r#"{"path":"withheld.txt"}"#),
                // A second file: identical reads in one batch are sent once.
                ("denied-read-b", "read_file", r#"{"path":"withheld-b.txt"}"#),
                (
                    "denied-write",
                    "write_file",
                    r#"{"path":"withheld.txt","content":"must never be written"}"#,
                ),
                ("missing-tool", "unregistered_tool", "{}"),
            ]
            .into_iter()
            .map(|(id, name, args)| {
                ToolCall::local(
                    ToolCallId::new(id).unwrap(),
                    ToolName::new(name).unwrap(),
                    args.to_owned(),
                )
            })
            .collect();
            ProviderCompletion {
                tool_calls: calls,
                finish_reason: Some(FinishReason::ToolCalls),
                ..Default::default()
            }
        } else {
            ProviderCompletion {
                content: Some("done".into()),
                finish_reason: Some(FinishReason::Stop),
                ..Default::default()
            }
        };
        Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
            Box::new(completion),
        ))])))
    }
}

fn assert_results(messages: &[Message]) {
    let results: Vec<_> = messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult {
                tool_call_id,
                tool_name,
                status,
                content,
                ..
            } => Some((tool_call_id.as_str(), tool_name, status, content)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results
            .iter()
            .map(|(id, _, status, _)| (*id, **status))
            .collect::<Vec<_>>(),
        [
            ("denied-read-a", ToolStatus::Denied),
            ("denied-read-b", ToolStatus::Denied),
            ("denied-write", ToolStatus::Denied),
            ("missing-tool", ToolStatus::Error)
        ]
    );
    for (_, name, _, body) in &results[..3] {
        assert_eq!(
            **body,
            PermissionDenied::new((*name).clone(), DenialReason::UserDenied).to_json()
        );
    }
    assert!(
        !format!("{messages:?}").contains(PRIVATE_CONTENT),
        "no withheld file body may reach the provider"
    );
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

struct Typed {
    guest: wasmtime::Store<HostState>,
    instance: embed::Embed,
    session: ResourceAny,
    id: String,
}

impl Typed {
    async fn open(disk: &Disk, backend: Arc<dyn SessionBackend>, provider: Arc<Provider>) -> anyhow::Result<Self> {
        let engine = engine()?;
        let component = Component::from_file(
            &engine,
            support::required_component("trogonai-embed.wasm").expect("embed component required"),
        )?;
        let capabilities = NativeCapabilityOptions::default()
            .with_workspace_info(disk.info())
            .with_tool_roles(Arc::new(
                NativeToolRoles::load(
                    &[
                        ToolComponentPath::new(
                            support::required_component("trogonai-workspace-read-tool.wasm").expect("read role"),
                        )?,
                        ToolComponentPath::new(
                            support::required_component("trogonai-write-tool.wasm").expect("write role"),
                        )?,
                    ],
                    Some(&disk.workspace),
                )
                .await?,
            ));
        capabilities.check_tool_roles()?;
        let wasi = wasmtime_wasi::WasiCtx::builder()
            .env("TROGONAI_AGENT_PERMISSION_MODE", "ask")
            .build();
        let state = HostState::native_with_wasi(HostStores::in_memory().with_sessions(backend), capabilities, wasi)
            .with_store_scope(disk.scope())
            .with_provider_service(support::host_provider_service(provider));
        let mut guest = store(&engine, state);
        let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
        let agent = instance.trogonstack_trogonai_agent();
        let session = guest
            .run_concurrent(async |a| {
                agent
                    .call_open(a, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                    .await
            })
            .await??
            .map_err(|e| anyhow::anyhow!("open: {e:?}"))?;
        let id = guest
            .run_concurrent(async |a| agent.session().call_id(a, session).await)
            .await??;
        Ok(Self {
            guest,
            instance,
            session,
            id,
        })
    }

    async fn prompt(&mut self, text: &str) -> anyhow::Result<CommandResult> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        Ok(self
            .guest
            .run_concurrent(async |a| {
                agent
                    .session()
                    .call_prompt(a, session, "turn".into(), text.into(), Vec::new())
                    .await
            })
            .await??)
    }

    async fn finished(&mut self) -> anyhow::Result<CommandResult> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        tokio::time::timeout(
            Duration::from_secs(20),
            self.guest.run_concurrent(async |a| {
                loop {
                    let receipt = agent.session().call_command_status(a, session, "turn".into()).await?;
                    if receipt.disposition != Disposition::Pending {
                        return Ok::<_, anyhow::Error>(receipt);
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }),
        )
        .await??
    }

    async fn drive(&mut self) -> anyhow::Result<Vec<SessionEvent>> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        let events = self
            .guest
            .run_concurrent(async |a| agent.session().call_events(a, session, None).await)
            .await??
            .map_err(|e| anyhow::anyhow!("events: {e:?}"))?;
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        events.pipe(&mut self.guest, Forward(send))?;
        tokio::time::timeout(
            Duration::from_secs(20),
            self.guest.run_concurrent(async |a| {
                let mut all = Vec::new();
                let mut asked = Vec::new();
                while let Some(event) = receive.recv().await {
                    if let Observation::PermissionRequested(ref p) = event.event {
                        assert!(!asked.contains(&p.call_id), "one question per call");
                        asked.push(p.call_id.clone());
                        let receipt = agent
                            .session()
                            .call_respond_permission(
                                a,
                                session,
                                format!("answer-{}", p.request_id),
                                p.request_id,
                                PermissionChoice::RejectOnce,
                            )
                            .await?;
                        assert_eq!(receipt.disposition, Disposition::Accepted);
                    }
                    all.push(event);
                }
                let finished: Vec<_> = all
                    .iter()
                    .filter_map(|event| match &event.event {
                        Observation::ToolFinished(result) => Some(result),
                        _ => None,
                    })
                    .collect();
                let errors: Vec<_> = all
                    .iter()
                    .filter_map(|event| match &event.event {
                        Observation::Error(error) => Some(error),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    asked,
                    ["denied-read-a", "denied-read-b", "denied-write"],
                    "finished tools: {finished:?}; turn errors: {errors:?}"
                );
                Ok::<_, anyhow::Error>(all)
            }),
        )
        .await??
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn guest_denials_and_real_failure_keep_distinct_status_after_disk_reopen() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    std::fs::write(disk.workspace.join("withheld.txt"), PRIVATE_CONTENT)?;
    std::fs::write(disk.workspace.join("withheld-b.txt"), PRIVATE_CONTENT)?;
    let provider = Provider::new(true);
    let mut typed = Typed::open(&disk, disk.backend().await?, provider.clone()).await?;
    assert_eq!(
        typed.prompt("read and write only with permission").await?.disposition,
        Disposition::Pending
    );
    let events = typed.drive().await?;
    assert!(matches!(
        events.last().map(|e| &e.event),
        Some(Observation::TurnFinished(TurnOutcome::Completed))
    ));
    let receipt = typed.finished().await?;
    assert_eq!(receipt.disposition, Disposition::Accepted);
    assert!(receipt.message.is_none(), "{receipt:?}");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(&e.event, Observation::ToolFinished(t) if t.outcome == ToolOutcome::Denied))
            .count(),
        3
    );
    assert_eq!(
        std::fs::read_to_string(disk.workspace.join("withheld.txt"))?,
        PRIVATE_CONTENT,
        "denial must have zero write effect"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_results(&provider.requests.lock().unwrap()[1].messages);
    let id = typed.id.clone();
    typed.session.resource_drop_async(&mut typed.guest).await?;
    drop(typed);
    let before = disk.state(&id).await?;
    let mut restored = Vec::new();
    trogonai_harness_session::history_messages::append_history_messages(&mut restored, before.history.turns());
    assert_results(&restored);
    let reopened = Provider::new(false);
    let frames = restart_disk::reopen_core(&disk, &id, reopened.clone(), Some("continue after reopen")).await?;
    assert_eq!(reopened.calls.load(Ordering::SeqCst), 1);
    assert_results(&reopened.requests.lock().unwrap()[0].messages);
    let rendered = serde_json::to_string(&frames)?;
    assert!(!rendered.contains(PRIVATE_CONTENT));
    assert_eq!(
        std::fs::read_to_string(disk.workspace.join("withheld.txt"))?,
        PRIVATE_CONTENT
    );
    Ok(())
}
