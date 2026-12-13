//! Guest-driven typed session, replay and retry proofs with an offline provider.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/native_image_disk.rs"]
mod native_image_disk;
mod support;

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::stream;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, ProviderUsage};
use trogonai_harness_wasmtime_host::Capability;
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Disposition, Observation, SessionError, SessionEvent, TokenCount, TurnOutcome,
};
use trogonai_harness_wasmtime_host::{HostProviderBackend, HostState, embed, embed_linker, engine, store};
use trogonai_harness_wasmtime_host::{HostStores, NativeCapabilityOptions, SessionBackend, StoreScope};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, Source, StreamConsumer, StreamResult};

struct Provider(Arc<AtomicUsize>);

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(stream::iter([
            Ok(StreamEvent::Content("hello from the provider".to_owned())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some("hello from the provider".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                usage: ProviderUsage {
                    input_tokens: Some(4),
                    output_tokens: Some(5),
                    ..ProviderUsage::default()
                },
                ..ProviderCompletion::default()
            }))),
        ])))
    }
}

struct Collect {
    events: Arc<Mutex<Vec<SessionEvent>>>,
    limit: usize,
    done: Option<tokio::sync::oneshot::Sender<()>>,
}

impl StreamConsumer<HostState> for Collect {
    type Item = SessionEvent;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, SessionEvent>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut events = self.events.lock().unwrap();
        let mut buffer = Vec::with_capacity(self.limit.saturating_sub(events.len()).min(256));
        source.read(store, &mut buffer)?;
        events.extend(buffer);
        Poll::Ready(Ok(if events.len() == self.limit {
            StreamResult::Dropped
        } else {
            StreamResult::Completed
        }))
    }
}

impl Drop for Collect {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn typed_turn_retries_and_dropped_stream_reconnect_keep_exact_order() -> anyhow::Result<()> {
    let path = support::required_component("trogonai-embed.wasm").expect("component required");
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let calls = Arc::new(AtomicUsize::new(0));
    let mut store = store(
        &engine,
        HostState::in_memory()
            .with_provider_service(support::host_provider_service(Arc::new(Provider(Arc::clone(&calls))))),
    );
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| {
            agent
                .call_open(accessor, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let session_id = store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
        .await??;
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "hello".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    tokio::time::timeout(
        Duration::from_secs(15),
        store.run_concurrent(async |accessor| {
            loop {
                let result = agent
                    .session()
                    .call_command_status(accessor, session, "request-1".to_owned())
                    .await?;
                if result.disposition == Disposition::Accepted {
                    anyhow::ensure!(result.message.is_none(), "turn failed: {:?}", result.message);
                    return Ok::<_, anyhow::Error>(());
                }
                anyhow::ensure!(result.disposition == Disposition::Pending, "turn ended: {result:?}");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await???;
    let again = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "hello".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(again.disposition, Disposition::Accepted);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "retry must not send another model request"
    );
    let changed = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "different".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(changed.disposition, Disposition::Rejected);
    let mut all = Vec::new();
    for limit in [2, usize::MAX] {
        let after = all.last().map(|event: &SessionEvent| event.seq);
        let stream = store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, after).await)
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let events = Arc::new(Mutex::new(Vec::new()));
        let (send, receive) = tokio::sync::oneshot::channel();
        stream.pipe(
            &mut store,
            Collect {
                events: Arc::clone(&events),
                limit,
                done: Some(send),
            },
        )?;
        tokio::time::timeout(Duration::from_secs(15), store.run_concurrent(async |_| receive.await)).await???;
        all.extend(std::mem::take(&mut *events.lock().unwrap()));
    }
    assert!(all.len() > 2, "must exercise partial stream consumption");
    for (index, event) in all.iter().enumerate() {
        assert_eq!(event.protocol_version, 1);
        assert_eq!(event.seq, index as u64 + 1);
        assert_eq!(event.session_id, session_id);
        assert!(event.turn_id > 0);
    }
    assert!(
        all.iter().any(
            |event| matches!(&event.event, Observation::TextChunk(chunk) if chunk.text == "hello from the provider")
        )
    );
    assert!(all.iter().any(
        |event| matches!(event.event, Observation::TokenUsage(usage) if matches!(usage.output, TokenCount::Exact(5)))
    ));
    assert!(matches!(
        all.last().map(|event| &event.event),
        Some(Observation::TurnFinished(TurnOutcome::Completed))
    ));
    assert!(matches!(
        store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, Some(u64::MAX)).await)
            .await??,
        Err(SessionError::InvalidCursor)
    ));
    session.resource_drop_async(&mut store).await?;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn configuration_that_carries_a_credential_is_refused() -> anyhow::Result<()> {
    let path = support::required_component("trogonai-embed.wasm").expect("component required");
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let mut store = store(&engine, HostState::in_memory());
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let secret = "super-secret-value";
    let opened = store
        .run_concurrent(async move |accessor| {
            agent
                .call_open(
                    accessor,
                    Some(format!(r#"{{"defaultModel":"rust/test1","credential":"{secret}"}}"#).into_bytes()),
                )
                .await
        })
        .await??;
    let Err(SessionError::Failed(message)) = opened else {
        anyhow::bail!("a credential in configuration was accepted: {opened:?}");
    };
    assert!(message.contains("cannot carry a credential"), "{message}");
    assert!(!message.contains(secret), "{message}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn typed_unsupported_backend_refuses_child_creation_without_child_provider_execution() -> anyhow::Result<()> {
    let path = support::required_component("trogonai-embed.wasm").expect("component required");
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let calls = Arc::new(AtomicUsize::new(0));
    let mut store = store(
        &engine,
        HostState::in_memory().with_provider_service(support::host_provider_service(Arc::new(RefusalProvider(
            Arc::clone(&calls),
        )))),
    );
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| {
            agent
                .call_open(accessor, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let session_id = store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
        .await??;
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "hello".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    tokio::time::timeout(
        Duration::from_secs(15),
        store.run_concurrent(async |accessor| {
            loop {
                let result = agent
                    .session()
                    .call_command_status(accessor, session, "request-1".to_owned())
                    .await?;
                if result.disposition == Disposition::Accepted {
                    anyhow::ensure!(result.message.is_none(), "turn failed: {:?}", result.message);
                    return Ok::<_, anyhow::Error>(());
                }
                anyhow::ensure!(result.disposition == Disposition::Pending, "turn ended: {result:?}");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await???;
    let again = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "hello".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(again.disposition, Disposition::Accepted);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "retry must not send another model request"
    );
    let changed = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "different".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(changed.disposition, Disposition::Rejected);
    let mut all = Vec::new();
    for limit in [2, usize::MAX] {
        let after = all.last().map(|event: &SessionEvent| event.seq);
        let stream = store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, after).await)
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let events = Arc::new(Mutex::new(Vec::new()));
        let (send, receive) = tokio::sync::oneshot::channel();
        stream.pipe(
            &mut store,
            Collect {
                events: Arc::clone(&events),
                limit,
                done: Some(send),
            },
        )?;
        tokio::time::timeout(Duration::from_secs(15), store.run_concurrent(async |_| receive.await)).await???;
        all.extend(std::mem::take(&mut *events.lock().unwrap()));
    }
    assert!(all.len() > 2, "must exercise partial stream consumption");
    for (index, event) in all.iter().enumerate() {
        assert_eq!(event.protocol_version, 1);
        assert_eq!(event.seq, index as u64 + 1);
        assert_eq!(event.session_id, session_id);
        assert!(event.turn_id > 0);
    }
    assert!(
        all.iter().any(
            |event| matches!(&event.event, Observation::TextChunk(chunk) if chunk.text == "hello from the provider")
        )
    );
    assert!(
        all.iter()
            .any(|event| matches!(event.event, Observation::TokenUsage(usage) if matches!(usage.output, TokenCount::Estimated(5))))
    );
    assert!(matches!(
        all.last().map(|event| &event.event),
        Some(Observation::TurnFinished(TurnOutcome::Completed))
    ));
    assert!(matches!(
        store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, Some(u64::MAX)).await)
            .await??,
        Err(SessionError::InvalidCursor)
    ));
    session.resource_drop_async(&mut store).await?;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn native_typed_child_completion_is_delivered_once_across_parent_retry_and_replay() -> anyhow::Result<()> {
    let path = support::required_component("trogonai-embed.wasm").expect("component required");
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let calls = Arc::new(AtomicUsize::new(0));
    let disk = NativeWorkspace::create()?;
    let workspace = disk.0.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let backend = native_image_disk::backend(&disk.0, &workspace).await?;
    let mut store = store(
        &engine,
        HostState::native(trogonai_harness_wasmtime_host::HostStores::in_memory().with_sessions(backend),
            trogonai_harness_wasmtime_host::NativeCapabilityOptions::default().with_workspace_info(
                trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::WorkspaceInfo {
                    root: workspace.to_string_lossy().into_owned(), cwd: workspace.to_string_lossy().into_owned(), home: "/home/trogonai".into(), git_available: false, ephemeral: false,
                    permission: trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
                }))
            .with_store_scope(trogonai_harness_wasmtime_host::StoreScope::isolated(trogonai_harness_session::layout::WorkspaceRoot::new(&workspace.to_string_lossy()).unwrap()))
            .with_provider_service(support::host_provider_service(Arc::new(
            NativeChildProvider(Arc::clone(&calls)),
        ))),
    );
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| {
            agent
                .call_open(accessor, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let session_id = store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
        .await??;
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "hello".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    tokio::time::timeout(
        Duration::from_secs(15),
        store.run_concurrent(async |accessor| {
            loop {
                let result = agent
                    .session()
                    .call_command_status(accessor, session, "request-1".to_owned())
                    .await?;
                if result.disposition == Disposition::Accepted {
                    anyhow::ensure!(result.message.is_none(), "turn failed: {:?}", result.message);
                    return Ok::<_, anyhow::Error>(());
                }
                anyhow::ensure!(result.disposition == Disposition::Pending, "turn ended: {result:?}");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await???;
    let again = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "hello".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(again.disposition, Disposition::Accepted);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "retry must not send another model request"
    );
    let changed = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "different".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(changed.disposition, Disposition::Rejected);
    let mut all = Vec::new();
    for limit in [2, usize::MAX] {
        let after = all.last().map(|event: &SessionEvent| event.seq);
        let stream = store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, after).await)
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let events = Arc::new(Mutex::new(Vec::new()));
        let (send, receive) = tokio::sync::oneshot::channel();
        stream.pipe(
            &mut store,
            Collect {
                events: Arc::clone(&events),
                limit,
                done: Some(send),
            },
        )?;
        tokio::time::timeout(Duration::from_secs(15), store.run_concurrent(async |_| receive.await)).await???;
        all.extend(std::mem::take(&mut *events.lock().unwrap()));
    }
    assert!(all.len() > 2, "must exercise partial stream consumption");
    for (index, event) in all.iter().enumerate() {
        assert_eq!(event.protocol_version, 1);
        assert_eq!(event.seq, index as u64 + 1);
        assert_eq!(event.session_id, session_id);
        assert!(event.turn_id > 0);
    }
    assert!(
        all.iter().any(
            |event| matches!(&event.event, Observation::TextChunk(chunk) if chunk.text == "hello from the provider")
        )
    );
    assert!(all.iter().any(
        |event| matches!(event.event, Observation::TokenUsage(usage) if matches!(usage.output, TokenCount::Exact(5)))
    ));
    assert!(matches!(
        all.last().map(|event| &event.event),
        Some(Observation::TurnFinished(TurnOutcome::Completed))
    ));
    assert!(matches!(
        store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, Some(u64::MAX)).await)
            .await??,
        Err(SessionError::InvalidCursor)
    ));
    session.resource_drop_async(&mut store).await?;
    Ok(())
}

struct ChildProvider(Arc<AtomicUsize>);

#[async_trait]
impl HostProviderBackend for ChildProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        if self.0.load(Ordering::SeqCst) == 0 {
            admission
                .admit()
                .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
            self.0.fetch_add(1, Ordering::SeqCst);
            let call = trogonai_harness_types::ToolCall::local(
                trogonai_harness_types::ToolCallId::new("delegate-child").expect("id"),
                trogonai_harness_types::ToolName::new("subagent").expect("tool"),
                serde_json::json!({"request":{"action":"run","task":"Return hello from the provider"}}).to_string(),
            );
            return Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
                ProviderCompletion {
                    tool_calls: vec![call],
                    finish_reason: Some(FinishReason::ToolCalls),
                    ..ProviderCompletion::default()
                },
            )))])));
        }
        for message in &request.messages {
            if let trogonai_harness_types::chat::Message::ToolResult {
                tool_call_id, content, ..
            } = message
                && tool_call_id.as_str() == "delegate-child"
            {
                assert!(
                    content.contains("hello from the provider"),
                    "child execution must complete before parent continuation: {content}"
                );
            }
        }
        Provider(Arc::clone(&self.0)).stream_admitted(request, admission).await
    }
}

struct NativeWorkspace(std::path::PathBuf);

impl NativeWorkspace {
    fn create() -> anyhow::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "trogonai-owned-child-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }
}

impl Drop for NativeWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct NativeChildProvider(Arc<AtomicUsize>);
#[async_trait]
impl HostProviderBackend for NativeChildProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        ChildProvider(Arc::clone(&self.0)).models().await
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        let synthetic_call = self.0.load(Ordering::SeqCst) == 0;
        let events = ChildProvider(Arc::clone(&self.0))
            .stream_admitted(request, admission)
            .await?;
        Ok(Box::pin(events.map(move |event| {
            event.map(|mut event| {
                if synthetic_call && let StreamEvent::Finished(reply) = &mut event {
                    // The scripted tool-call reply has known zero usage; omission makes the turn estimated.
                    reply.usage.input_tokens = Some(0);
                    reply.usage.output_tokens = Some(0);
                }
                event
            })
        })))
    }
}

struct RefusalProvider(Arc<AtomicUsize>);
#[async_trait]
impl HostProviderBackend for RefusalProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        ChildProvider(self.0.clone()).models().await
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        if self.0.load(Ordering::SeqCst) == 0 {
            return ChildProvider(self.0.clone()).stream_admitted(request, admission).await;
        }
        assert_eq!(
            self.0.load(Ordering::SeqCst),
            1,
            "no child or repeated provider execution"
        );
        let result = request
            .messages
            .iter()
            .find_map(|message| match message {
                trogonai_harness_types::chat::Message::ToolResult {
                    tool_call_id, content, ..
                } if tool_call_id.as_str() == "delegate-child" => Some(content),
                _ => None,
            })
            .expect("the second request must be the parent's refusal continuation, never a child request");
        let refusal: serde_json::Value = serde_json::from_str(result).unwrap();
        assert_eq!(refusal["ok"], false);
        assert!(refusal["child_id"].is_null(), "no child may be created: {refusal}");
        assert_eq!(refusal["status"], "rejected");
        assert_eq!(refusal["error_code"], "host_failure");
        Provider(self.0.clone()).stream_admitted(request, admission).await
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn native_typed_sensitive_child_allow() -> anyhow::Result<()> {
    native_typed_sensitive_child(Some(
        embed::exports::trogonstack::trogonai::agent::PermissionChoice::AllowOnce,
    ))
    .await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn native_typed_sensitive_child_always() -> anyhow::Result<()> {
    native_typed_sensitive_child(Some(
        embed::exports::trogonstack::trogonai::agent::PermissionChoice::AllowAlways,
    ))
    .await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn native_typed_sensitive_child_deny() -> anyhow::Result<()> {
    native_typed_sensitive_child(Some(
        embed::exports::trogonstack::trogonai::agent::PermissionChoice::RejectOnce,
    ))
    .await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn native_typed_sensitive_child_cancel() -> anyhow::Result<()> {
    native_typed_sensitive_child(None).await
}
async fn native_typed_sensitive_child(
    choice: Option<embed::exports::trogonstack::trogonai::agent::PermissionChoice>,
) -> anyhow::Result<()> {
    let path = support::required_component("trogonai-embed.wasm").expect("component required");
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let calls = Arc::new(AtomicUsize::new(0));
    let disk = NativeWorkspace::create()?;
    let workspace = disk.0.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    std::fs::write(workspace.join("approval-control"), "APPROVED_CHILD_READ")?;
    let backend = native_image_disk::backend(&disk.0, &workspace).await?;
    let mut store = store(
        &engine,
        HostState::native(trogonai_harness_wasmtime_host::HostStores::in_memory().with_sessions(backend.clone()),
            trogonai_harness_wasmtime_host::NativeCapabilityOptions::default().with_tool_roles(support::file_tool_roles(&workspace).await?).with_workspace_info(
                trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::WorkspaceInfo {
                    root: workspace.to_string_lossy().into_owned(), cwd: workspace.to_string_lossy().into_owned(), home: "/home/trogonai".into(), git_available: false, ephemeral: false,
                    permission: trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
                }))
            .with_store_scope(trogonai_harness_wasmtime_host::StoreScope::isolated(trogonai_harness_session::layout::WorkspaceRoot::new(&workspace.to_string_lossy()).unwrap()))
            .with_provider_service(support::host_provider_service(Arc::new(
            SensitiveChildProvider { calls: calls.clone(), path: workspace.join("approval-control").to_string_lossy().into_owned(), deny: matches!(choice, Some(embed::exports::trogonstack::trogonai::agent::PermissionChoice::RejectOnce)) },
        ))),
    );
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| {
            agent
                .call_open(accessor, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let session_id = store
        .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
        .await??;
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "hello".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    let stream = store
        .run_concurrent(async |a| agent.session().call_events(a, session, None).await)
        .await??
        .map_err(|e| anyhow::anyhow!("events {e:?}"))?;
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    stream.pipe(&mut store, ApprovalForward(send))?;
    let application = store.data().application_client();
    let other_account = HostState::with_in_memory_stores(
        trogonai_harness_wasmtime_host::HostStores::in_memory().with_sessions(backend),
    )
    .with_store_scope(trogonai_harness_wasmtime_host::StoreScope::isolated(
        trogonai_harness_session::layout::WorkspaceRoot::new(&workspace.to_string_lossy()).unwrap(),
    ))
    .application_client();
    let mut approvals = 0;
    tokio::time::timeout(
        Duration::from_secs(15),
        store.run_concurrent(async |a| {
            while let Some(event) = receive.recv().await {
                if let Observation::PermissionRequested(permission) = event.event {
                    approvals += 1;
                    assert_eq!(approvals, 1, "no duplicate child approval");
                    assert_eq!(permission.call_id, "child-sensitive-read");
                    assert_eq!(calls.load(Ordering::SeqCst), 2, "child must await parent approval");
                    let reply = if let Some(choice) = choice {
                        let offers = application
                            .pending_approvals()
                            .await
                            .map_err(|error| anyhow::anyhow!("host approval offers: {error:?}"))?;
                        anyhow::ensure!(offers.len() == 1, "one exact canonical child approval");
                        let answer = match choice {
                            embed::exports::trogonstack::trogonai::agent::PermissionChoice::AllowOnce => {
                                trogonai_harness_permissions::PromptAnswer::Once
                            }
                            embed::exports::trogonstack::trogonai::agent::PermissionChoice::AllowAlways => {
                                trogonai_harness_permissions::PromptAnswer::Always
                            }
                            embed::exports::trogonstack::trogonai::agent::PermissionChoice::RejectOnce => {
                                trogonai_harness_permissions::PromptAnswer::Deny
                            }
                        };
                        anyhow::ensure!(
                            other_account.answer_approval(&offers[0], answer).await.is_err(),
                            "another account cannot use the reviewed offer"
                        );
                        application
                            .answer_approval(&offers[0], answer)
                            .await
                            .map_err(|error| anyhow::anyhow!("host client approval: {error:?}"))?;
                        anyhow::ensure!(
                            application.answer_approval(&offers[0], answer).await.is_err(),
                            "a reviewed offer cannot be replayed"
                        );
                        agent
                            .session()
                            .call_respond_permission(
                                a,
                                session,
                                "approval-answer".into(),
                                permission.request_id,
                                choice,
                            )
                            .await?
                    } else {
                        agent.session().call_cancel(a, session, "cancel-child".into()).await?
                    };
                    assert_eq!(reply.disposition, Disposition::Accepted);
                    let replay = if let Some(choice) = choice {
                        agent
                            .session()
                            .call_respond_permission(
                                a,
                                session,
                                "approval-answer".into(),
                                permission.request_id,
                                choice,
                            )
                            .await?
                    } else {
                        agent.session().call_cancel(a, session, "cancel-child".into()).await?
                    };
                    assert_eq!(
                        replay.disposition,
                        Disposition::Accepted,
                        "retry must reuse the settled command"
                    );
                }
            }
            Ok::<_, anyhow::Error>(())
        }),
    )
    .await???;
    assert_eq!(approvals, 1, "sensitive child must route approval to parent");
    if choice.is_none() {
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "cancellation must prevent continuation"
        );
        session.resource_drop_async(&mut store).await?;
        return Ok(());
    }
    tokio::time::timeout(
        Duration::from_secs(15),
        store.run_concurrent(async |accessor| {
            loop {
                let result = agent
                    .session()
                    .call_command_status(accessor, session, "request-1".to_owned())
                    .await?;
                if result.disposition == Disposition::Accepted {
                    anyhow::ensure!(result.message.is_none(), "turn failed: {:?}", result.message);
                    return Ok::<_, anyhow::Error>(());
                }
                anyhow::ensure!(result.disposition == Disposition::Pending, "turn ended: {result:?}");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await???;
    let again = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "hello".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(again.disposition, Disposition::Accepted);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "retry must not send another model request"
    );
    let changed = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    "request-1".to_owned(),
                    "different".to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(changed.disposition, Disposition::Rejected);
    let mut all = Vec::new();
    for limit in [2, usize::MAX] {
        let after = all.last().map(|event: &SessionEvent| event.seq);
        let stream = store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, after).await)
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let events = Arc::new(Mutex::new(Vec::new()));
        let (send, receive) = tokio::sync::oneshot::channel();
        stream.pipe(
            &mut store,
            Collect {
                events: Arc::clone(&events),
                limit,
                done: Some(send),
            },
        )?;
        tokio::time::timeout(Duration::from_secs(15), store.run_concurrent(async |_| receive.await)).await???;
        all.extend(std::mem::take(&mut *events.lock().unwrap()));
    }
    assert!(all.len() > 2, "must exercise partial stream consumption");
    for (index, event) in all.iter().enumerate() {
        assert_eq!(event.protocol_version, 1);
        assert_eq!(event.seq, index as u64 + 1);
        assert_eq!(event.session_id, session_id);
        assert!(event.turn_id > 0);
    }
    assert!(
        all.iter().any(
            |event| matches!(&event.event, Observation::TextChunk(chunk) if chunk.text == "hello from the provider")
        )
    );
    assert!(all.iter().any(
        |event| matches!(event.event, Observation::TokenUsage(usage) if matches!(usage.output, TokenCount::Exact(5)))
    ));
    assert!(matches!(
        all.last().map(|event| &event.event),
        Some(Observation::TurnFinished(TurnOutcome::Completed))
    ));
    assert!(matches!(
        store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, Some(u64::MAX)).await)
            .await??,
        Err(SessionError::InvalidCursor)
    ));
    session.resource_drop_async(&mut store).await?;
    Ok(())
}

struct ApprovalForward(
    tokio::sync::mpsc::UnboundedSender<
        trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::SessionEvent,
    >,
);

impl wasmtime::component::StreamConsumer<HostState> for ApprovalForward {
    type Item = trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::SessionEvent;

    fn poll_consume(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        store: wasmtime::StoreContextMut<HostState>,
        mut source: wasmtime::component::Source<'_, Self::Item>,
        _finish: bool,
    ) -> std::task::Poll<wasmtime::Result<wasmtime::component::StreamResult>> {
        let mut buffer = Vec::with_capacity(64);
        source.read(store, &mut buffer)?;
        for event in buffer {
            if self.0.send(event).is_err() {
                return std::task::Poll::Ready(Ok(wasmtime::component::StreamResult::Dropped));
            }
        }
        std::task::Poll::Ready(Ok(wasmtime::component::StreamResult::Completed))
    }
}

struct SensitiveChildProvider {
    calls: Arc<AtomicUsize>,
    path: String,
    deny: bool,
}
#[async_trait]
impl HostProviderBackend for SensitiveChildProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        ChildProvider(self.calls.clone()).models().await
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        let count = self.calls.load(Ordering::SeqCst);
        if count == 1 {
            admission
                .admit()
                .map_err(|e| ProviderError::Unauthorized(e.to_string()))?;
            self.calls.fetch_add(1, Ordering::SeqCst);
            return Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
                ProviderCompletion {
                    tool_calls: vec![trogonai_harness_types::ToolCall::local(
                        trogonai_harness_types::ToolCallId::new("child-sensitive-read").unwrap(),
                        trogonai_harness_types::ToolName::new("read_file").unwrap(),
                        serde_json::json!({"path":self.path}).to_string(),
                    )],
                    finish_reason: Some(FinishReason::ToolCalls),
                    usage: ProviderUsage {
                        input_tokens: Some(0),
                        output_tokens: Some(0),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )))])));
        }
        if count == 2 {
            let results: Vec<_> = request
                .messages
                .iter()
                .filter_map(|m| match m {
                    trogonai_harness_types::chat::Message::ToolResult {
                        tool_call_id,
                        content,
                        status,
                        ..
                    } if tool_call_id.as_str() == "child-sensitive-read" => Some((content, status)),
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 1);
            if self.deny {
                assert_ne!(*results[0].1, trogonai_harness_types::ToolStatus::Success);
            } else {
                assert!(
                    results[0].0.contains("APPROVED_CHILD_READ"),
                    "child tool result: {:?}",
                    results[0]
                );
            }
        }
        NativeChildProvider(self.calls.clone())
            .stream_admitted(request, admission)
            .await
    }
}

struct OrdinaryLifecycleProvider {
    child: Arc<Mutex<Option<String>>>,
    child_calls: Arc<AtomicUsize>,
}
#[async_trait]
impl HostProviderBackend for OrdinaryLifecycleProvider {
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
        let child_turn = request.messages.iter().any(|message| matches!(message, trogonai_harness_types::chat::Message::User { content, .. } if support::runtime_note::without_note(content) == "ordinary child work"));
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
                let created: serde_json::Value = serde_json::from_str(support::runtime_note::without_note(created))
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

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn native_typed_ordinary_create_configure_queue_and_resume_use_host_application_authority() -> anyhow::Result<()>
{
    let path = support::required_component("trogonai-embed.wasm").expect("component required");
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let disk = NativeWorkspace::create()?;
    let workspace = disk.0.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let backend = native_image_disk::backend(&disk.0, &workspace).await?;
    let scope = StoreScope::isolated(WorkspaceRoot::new(&workspace.to_string_lossy()).unwrap());
    let child = Arc::new(Mutex::new(None));
    let child_calls = Arc::new(AtomicUsize::new(0));
    let state = HostState::native(
        HostStores::in_memory().with_sessions(backend.clone()),
        NativeCapabilityOptions::default().with_workspace_info(
            trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::WorkspaceInfo {
                root: workspace.to_string_lossy().into_owned(),
                cwd: workspace.to_string_lossy().into_owned(),
                home: "/home/trogonai".into(),
                git_available: false,
                ephemeral: false,
                permission:
                    trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
            },
        ),
    )
    .with_store_scope(scope.clone())
    .with_provider_service(support::host_provider_service(Arc::new(OrdinaryLifecycleProvider {
        child: child.clone(),
        child_calls: child_calls.clone(),
    })));
    let mut store = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |a| {
            agent
                .call_open(a, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let root = store
        .run_concurrent(async |a| agent.session().call_id(a, session).await)
        .await??;
    let pending = store
        .run_concurrent(async |a| {
            agent
                .session()
                .call_prompt(
                    a,
                    session,
                    "ordinary-lifecycle".into(),
                    "exercise ordinary lifecycle".into(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(pending.disposition, Disposition::Pending);
    tokio::time::timeout(
        Duration::from_secs(15),
        store.run_concurrent(async |a| {
            loop {
                let status = agent
                    .session()
                    .call_command_status(a, session, "ordinary-lifecycle".into())
                    .await?;
                if status.disposition == Disposition::Accepted {
                    anyhow::ensure!(status.message.is_none(), "ordinary lifecycle failed: {status:?}");
                    break;
                }
                anyhow::ensure!(
                    status.disposition == Disposition::Pending,
                    "ordinary lifecycle refused: {status:?}"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Ok::<_, anyhow::Error>(())
        }),
    )
    .await???;
    let child = child.lock().unwrap().clone().expect("ordinary child");
    assert_eq!(child_calls.load(Ordering::SeqCst), 1);
    let control = backend
        .authority_read(&scope, root.clone(), root.clone(), child.clone(), true)
        .await
        .map_err(|error| anyhow::anyhow!("control: {error:?}"))?
        .expect("canonical ordinary control");
    let record = trogonai_harness_subagent::control_store::decode_transport(&control, &SessionId::new(&child)?)?;
    assert_eq!(record.configuration.name.as_str(), "reviewed-worker");
    assert_eq!(
        record.configuration.permission_mode,
        trogonai_harness_contracts::PermissionMode::Ask
    );
    assert_eq!(record.parent_id.as_ref().map(SessionId::as_str), Some(root.as_str()));
    session.resource_drop_async(&mut store).await?;
    drop(store);
    let reopened = HostState::with_in_memory_stores(HostStores::in_memory().with_sessions(backend.clone()))
        .with_store_scope(scope.new_session());
    reopened
        .resume_application_session(SessionId::new(&root)?)
        .await
        .map_err(|error| anyhow::anyhow!("host resume: {error:?}"))?;
    assert!(
        reopened
            .session_load(child)
            .await
            .map_err(|error| anyhow::anyhow!("resumed child: {error:?}"))?
            .is_some()
    );
    assert_eq!(
        child_calls.load(Ordering::SeqCst),
        1,
        "resume must not replay completed work"
    );
    Ok(())
}

#[path = "support/retained_mutation.rs"]
mod retained_mutation;
// Its `state` helper is the terminal's; only the refusing policy is used here.
#[allow(dead_code)]
#[path = "support/terminal_parity_policy.rs"]
mod terminal_parity_policy;

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_retained_mutation_approval_commits_exact_preview() -> anyhow::Result<()> {
    retained_embed_mutation("allow_once").await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_retained_mutation_deny_has_no_effect() -> anyhow::Result<()> {
    retained_embed_mutation("reject_once").await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_retained_mutation_cancel_has_no_effect() -> anyhow::Result<()> {
    retained_embed_mutation("cancel").await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_retained_mutation_refuses_preimage_changed_during_approval() -> anyhow::Result<()> {
    retained_embed_mutation("stale").await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_retained_mutation_always_retains_the_reviewed_grant() -> anyhow::Result<()> {
    retained_embed_mutation("allow_always").await
}

/// A person approves, and the host then refuses to commit on that approval:
/// a refusal, which the typed event reports as Denied, not as a failure.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_retained_mutation_host_refusal_finishes_denied() -> anyhow::Result<()> {
    retained_embed_mutation("refused").await
}

async fn retained_embed_mutation(action: &str) -> anyhow::Result<()> {
    let disk = NativeWorkspace::create()?;
    let workspace = disk.0.join("workspace");
    std::fs::create_dir_all(workspace.join(".git"))?;
    std::fs::write(workspace.join(".git/config"), "original contents")?;
    let root = workspace.to_string_lossy().into_owned();
    let provider = retained_mutation::MutationProvider::shared(action == "allow_always");
    let engine = engine()?;
    let component = Component::from_file(&engine, support::required_component("trogonai-embed.wasm").unwrap())?;
    let capabilities = NativeCapabilityOptions::default()
        .with_tool_roles(support::file_tool_roles(std::path::Path::new(&root)).await?)
        .with_workspace_info(
            trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::WorkspaceInfo {
                root: root.clone(),
                cwd: root.clone(),
                home: "/home/trogonai".into(),
                git_available: false,
                ephemeral: true,
                permission:
                    trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
            },
        );
    let host = if action == "refused" {
        // The capabilities the native host grants for these stores and roles.
        HostState::with_stores(
            terminal_parity_policy::CountingPolicy {
                inner: trogonai_harness_wasmtime_host::NativeHostPolicy::new(capabilities),
                calls: Arc::default(),
                approvals: Arc::default(),
                refuses_approvals: true,
            },
            HostStores::in_memory(),
        )
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::PromptHistory,
            Capability::SessionStore,
            Capability::ResultStore,
            Capability::ToolCatalog,
            Capability::ToolCall,
            Capability::WorkspaceInfo,
        ])
    } else {
        HostState::native(HostStores::in_memory(), capabilities)
    };
    let mut store = store(
        &engine,
        host.with_store_scope(StoreScope::isolated(
            trogonai_harness_session::layout::WorkspaceRoot::new(&root).expect("absolute root"),
        ))
        .with_provider_service(support::host_provider_service(provider.clone())),
    );
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |a| {
            agent
                .call_open(a, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|e| anyhow::anyhow!("open: {e:?}"))?;
    let receipt = store
        .run_concurrent(async |a| {
            agent
                .session()
                .call_prompt(a, session, "retained-turn".into(), "update config".into(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    let stream = store
        .run_concurrent(async |a| agent.session().call_events(a, session, None).await)
        .await??
        .map_err(|e| anyhow::anyhow!("events: {e:?}"))?;
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    stream.pipe(&mut store, ApprovalForward(send))?;
    let mut approvals = 0;
    let mut finished = None;
    tokio::time::timeout(
        Duration::from_secs(20),
        store.run_concurrent(async |a| {
            while let Some(event) = receive.recv().await {
                if let Observation::PermissionRequested(question) = event.event {
                    approvals += 1;
                    assert_eq!(approvals, 1, "no duplicate file approval");
                    assert_eq!(question.call_id, "retained-write");
                    assert_eq!(
                        std::fs::read_to_string(workspace.join(".git/config"))?,
                        "original contents",
                        "staging cannot write before approval"
                    );
                    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
                    if action == "stale" {
                        std::fs::write(workspace.join(".git/config"), "external replacement")?;
                    }
                    let answer = if action == "cancel" {
                        agent
                            .session()
                            .call_cancel(a, session, "retained-cancel".into())
                            .await?
                    } else {
                        let choice = if action == "allow_always" {
                            embed::exports::trogonstack::trogonai::agent::PermissionChoice::AllowAlways
                        } else if action == "reject_once" {
                            embed::exports::trogonstack::trogonai::agent::PermissionChoice::RejectOnce
                        } else {
                            embed::exports::trogonstack::trogonai::agent::PermissionChoice::AllowOnce
                        };
                        agent
                            .session()
                            .call_respond_permission(a, session, "retained-answer".into(), question.request_id, choice)
                            .await?
                    };
                    assert_eq!(answer.disposition, Disposition::Accepted);
                } else if let Observation::ToolFinished(tool) = &event.event {
                    if tool.call_id == "retained-write" {
                        finished = Some(tool.outcome);
                    }
                } else if matches!(event.event, Observation::TurnFinished(_)) {
                    break;
                }
            }
            Ok::<_, anyhow::Error>(())
        }),
    )
    .await???;
    assert_eq!(approvals, 1);
    let actual = std::fs::read_to_string(workspace.join(".git/config"))?;
    assert_eq!(
        actual,
        match action {
            "allow_once" => "approved contents",
            "allow_always" => "second approved contents",
            "stale" => "external replacement",
            _ => "original contents",
        }
    );
    if action == "cancel" {
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    } else {
        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            if action == "allow_always" { 3 } else { 2 }
        );
        let results = provider.results.lock().unwrap();
        assert_eq!(
            results.len(),
            if action == "allow_always" { 2 } else { 1 },
            "results={results:?}"
        );
        if action == "allow_once" {
            assert!(results[0].1.contains("wrote "), "results={results:?}");
        }
        if action == "stale" {
            assert!(results[0].1.contains("not applied"), "results={results:?}");
        }
    }
    if action == "refused" {
        assert!(
            matches!(
                finished,
                Some(trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::ToolOutcome::Denied)
            ),
            "a host refusal after approval finishes Denied: {finished:?}"
        );
    }
    session.resource_drop_async(&mut store).await?;
    Ok(())
}
