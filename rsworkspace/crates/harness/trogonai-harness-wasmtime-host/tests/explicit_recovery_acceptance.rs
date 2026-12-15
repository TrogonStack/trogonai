//! Explicit continuation of plain Wasm checkpoints through a fresh ACP guest.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/native_image_disk.rs"]
mod native_image_disk;
#[allow(dead_code, reason = "shared disk fixture also supports other restart cases")]
#[path = "support/wasm_restart_disk.rs"]
mod restart_disk;
mod support;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use futures_util::task::AtomicWaker;
use restart_disk::Disk;
use tokio::io::{AsyncRead, ReadBuf};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent, ToolChoice,
};
use trogonai_harness_session::durable_state::{RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState};
use trogonai_harness_session::durable_state_codec::encode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::{
    CredentialAuthority, CredentialSource, FinishReason, Message, ModelId, ProviderCompletion, ProviderUsage, ToolCall,
    ToolCallId, ToolName,
};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::Disposition;
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, SessionBackend, StoreScope, core, core_linker,
    embed, embed_linker, engine, store,
};
use wasmtime::component::Component;
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

const PROMPT: &str = "continue the original accepted turn after reopening";
const ANSWER: &str = "EXPLICIT_RECOVERY_COMPLETE";
const UNCERTAIN_FILE: &str = "uncertain-effect.txt";
const EXISTING_EFFECT: &str = "host-observed effect must not be repeated";

fn uncertain_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("uncertain-write").unwrap(),
        ToolName::new("write_file").unwrap(),
        serde_json::json!({"path":UNCERTAIN_FILE,"content":"REPLAYED_UNCERTAIN_EFFECT"}).to_string(),
    )
}

enum Reply {
    Hold(Arc<tokio::sync::Notify>),
    Answer,
    RepeatUncertain,
}

struct RecoveryProvider {
    root: PathBuf,
    workspace: PathBuf,
    id: Mutex<Option<String>>,
    reply: Reply,
    calls: AtomicUsize,
    checkpoints: Mutex<Vec<RecoveryCheckpoint>>,
}

impl RecoveryProvider {
    fn new(disk: &Disk, id: Option<String>, reply: Reply) -> Arc<Self> {
        Arc::new(Self {
            root: disk.root.clone(),
            workspace: disk.workspace.clone(),
            id: Mutex::new(id),
            reply,
            calls: AtomicUsize::new(0),
            checkpoints: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl HostProviderBackend for RecoveryProvider {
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
        assert_eq!(
            self.calls.fetch_add(1, Ordering::SeqCst),
            0,
            "no implicit request or replay"
        );
        let users: Vec<_> = request
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::User { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        let guidance = match &self.reply {
            Reply::Hold(_) => None,
            Reply::Answer => Some(
                "The provider response was interrupted before any assistant output or tool activity escaped. Re-run the response for the same user request.",
            ),
            Reply::RepeatUncertain => Some(
                "The response stream was interrupted after provider tool activity with an uncertain outcome. Reconcile the existing evidence before proposing any repeat action. Do not blindly replay the tool.",
            ),
        };
        let recovery_note = guidance.map(|guidance| {
            format!("\n\n<context-note kind=\"runtime-guidance\">\n<network_recovery>\n{guidance}\n</network_recovery>\n</context-note>")
        });
        let expected_user = format!("{PROMPT}{}", recovery_note.as_deref().unwrap_or_default());
        // The turn's step-count notes sit between the prompt and the recovery
        // note; they are not what this test pins, so they are dropped.
        let users: Vec<String> = users
            .into_iter()
            .map(|user| match &recovery_note {
                Some(note) if user.starts_with(PROMPT) && user.ends_with(note.as_str()) => {
                    format!("{PROMPT}{note}")
                }
                Some(_) => user.to_owned(),
                None => support::runtime_note::without_note(user).to_owned(),
            })
            .collect();
        assert_eq!(
            users,
            [expected_user],
            "provider phase={}; users={users:#?}; full messages={:#?}",
            match &self.reply {
                Reply::Hold(_) => "initial interrupted prompt",
                Reply::Answer => "explicit recovery answer",
                Reply::RepeatUncertain => "uncertain tool reconciliation",
            },
            request.messages,
        );
        let id = self.id.lock().unwrap().clone().expect("opened session id");
        let backend = native_image_disk::backend(&self.root, &self.workspace).await.unwrap();
        let scope = StoreScope::isolated(WorkspaceRoot::new(&self.workspace.to_string_lossy()).unwrap());
        let saved = backend.session_load(&scope, id).await.unwrap().unwrap();
        let state = restart_disk::decode(&saved.value).unwrap();
        let checkpoint = state
            .recovery_checkpoint
            .expect("provider delivery follows durable reservation");
        assert_eq!(checkpoint.user.text, PROMPT);
        assert!(checkpoint.attempts.outstanding_reservation());
        self.checkpoints.lock().unwrap().push(checkpoint);
        drop(backend);
        match &self.reply {
            Reply::Hold(pending) => {
                let pending = pending.clone();
                Ok(Box::pin(stream::poll_fn(move |_| {
                    pending.notify_one();
                    Poll::Pending
                })))
            }
            Reply::Answer => Ok(Box::pin(stream::iter([
                Ok(StreamEvent::Content(ANSWER.into())),
                Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    content: Some(ANSWER.into()),
                    finish_reason: Some(FinishReason::Stop),
                    usage: exact_usage(),
                    ..Default::default()
                }))),
            ]))),
            Reply::RepeatUncertain => {
                assert_eq!(
                    request.tool_choice,
                    ToolChoice::None,
                    "reconciliation cannot authorize another tool effect"
                );
                Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
                    ProviderCompletion {
                        tool_calls: vec![uncertain_call()],
                        finish_reason: Some(FinishReason::ToolCalls),
                        usage: exact_usage(),
                        ..Default::default()
                    },
                )))])))
            }
        }
    }
}

fn exact_usage() -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(0),
        output_tokens: Some(0),
        ..Default::default()
    }
}

async fn interrupted_prompt(disk: &Disk) -> anyhow::Result<(String, RecoveryCheckpoint)> {
    let pending = Arc::new(tokio::sync::Notify::new());
    let provider = RecoveryProvider::new(disk, None, Reply::Hold(pending.clone()));
    let engine = engine()?;
    let component = Component::from_file(
        &engine,
        support::required_component("trogonai-embed.wasm").expect("embed component"),
    )?;
    let backend = disk.backend().await?;
    let state = HostState::native(
        HostStores::in_memory().with_sessions(backend.clone()),
        NativeCapabilityOptions::default().with_workspace_info(disk.info()),
    )
    .with_store_scope(disk.scope())
    .with_provider_service(support::host_provider_service(provider.clone()));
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
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let id = guest
        .run_concurrent(async |a| agent.session().call_id(a, session).await)
        .await??;
    *provider.id.lock().unwrap() = Some(id.clone());
    let receipt = guest
        .run_concurrent(async |a| {
            agent
                .session()
                .call_prompt(a, session, "interrupted".into(), PROMPT.into(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    tokio::time::timeout(
        Duration::from_secs(20),
        guest.run_concurrent(async |_| pending.notified().await),
    )
    .await??;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let checkpoint = provider.checkpoints.lock().unwrap()[0].clone();
    assert_eq!(checkpoint.attempts.consumed(), 0);
    assert!(checkpoint.attempts.remaining() > 1);
    drop(guest);
    drop(backend);
    drop(provider);
    let saved = disk.state(&id).await?;
    assert!(saved.history.is_empty());
    assert_eq!(saved.recovery_checkpoint, Some(checkpoint.clone()));
    Ok((id, checkpoint))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built core and embed components")]
#[tokio::test]
async fn fresh_core_explicitly_continues_plain_wasm_checkpoint_without_resetting_budget() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let (id, checkpoint) = interrupted_prompt(&disk).await?;
    let provider = RecoveryProvider::new(&disk, Some(id.clone()), Reply::Answer);
    let frames = continue_core(&disk, &id, provider.clone()).await?;
    let response = frames
        .iter()
        .find(|frame| frame["id"] == "continued")
        .expect("continuation response");
    assert!(response["error"].is_null(), "explicit continuation failed: {response}");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let resumed = provider.checkpoints.lock().unwrap()[0].clone();
    assert_eq!(resumed.turn_id, checkpoint.turn_id);
    assert_eq!(resumed.authority, checkpoint.authority);
    assert_eq!(resumed.user, checkpoint.user);
    assert_eq!(resumed.attempts.max(), checkpoint.attempts.max());
    assert_eq!(resumed.attempts.consumed(), checkpoint.attempts.consumed() + 1);
    assert_eq!(resumed.attempts.remaining() + 1, checkpoint.attempts.remaining());
    let saved = disk.state(&id).await?;
    assert!(saved.recovery_checkpoint.is_none());
    assert_eq!(
        saved
            .history
            .turns()
            .iter()
            .filter(|turn| turn.user().is_some_and(|user| user.text == PROMPT))
            .count(),
        1
    );
    assert!(
        saved
            .history
            .turns()
            .iter()
            .any(|turn| turn.assistant_text() == Some(ANSWER))
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built core and embed components")]
#[tokio::test]
async fn explicit_plain_wasm_recovery_reconciles_uncertain_tool_without_replaying_effect() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let (id, _) = interrupted_prompt(&disk).await?;
    std::fs::write(disk.workspace.join(UNCERTAIN_FILE), EXISTING_EFFECT)?;
    let backend = disk.backend().await?;
    let saved = backend
        .session_load(&disk.scope(), id.clone())
        .await
        .map_err(|error| anyhow::anyhow!("load uncertain fixture: {error:?}"))?
        .unwrap();
    let mut state = restart_disk::decode(&saved.value)?;
    let checkpoint = state.recovery_checkpoint.as_mut().unwrap();
    checkpoint.tool_state = RecoveryToolState::Uncertain;
    checkpoint
        .execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![uncertain_call()], Vec::new()));
    let mut encoded = String::new();
    encode_state(&mut encoded, &state)?;
    backend
        .session_commit(&disk.scope(), id.clone(), encoded.into_bytes(), Some(saved.revision))
        .await
        .map_err(|error| anyhow::anyhow!("publish uncertain fixture: {error:?}"))?;
    drop(backend);
    let provider = RecoveryProvider::new(&disk, Some(id.clone()), Reply::RepeatUncertain);
    let frames = continue_core(&disk, &id, provider.clone()).await?;
    let response = frames
        .iter()
        .find(|frame| frame["id"] == "continued")
        .expect("continuation response");
    assert!(
        response["error"].is_null(),
        "uncertain recovery was not admitted: {response}"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read_to_string(disk.workspace.join(UNCERTAIN_FILE))?,
        EXISTING_EFFECT
    );
    let saved = disk.state(&id).await?;
    let checkpoint = saved.recovery_checkpoint.expect("uncertain tool remains paused");
    assert_eq!(checkpoint.tool_state, RecoveryToolState::Uncertain);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built core and embed components")]
#[tokio::test]
async fn host_resume_refuses_stored_credential_and_history_only_checkpoints() -> anyhow::Result<()> {
    for history_only in [false, true] {
        let disk = Disk::new()?;
        let (id, _) = interrupted_prompt(&disk).await?;
        let backend = disk.backend().await?;
        let saved = backend
            .session_load(&disk.scope(), id.clone())
            .await
            .map_err(|error| anyhow::anyhow!("load authority fixture: {error:?}"))?
            .unwrap();
        let mut state = restart_disk::decode(&saved.value)?;
        let checkpoint = state.recovery_checkpoint.as_mut().unwrap();
        if history_only {
            checkpoint.disposition = RecoveryCheckpointDisposition::HistoryOnly;
        } else {
            checkpoint.authority.credential_source = Some(CredentialSource::StoredKey);
            checkpoint.authority.credential_identity = CredentialAuthority::derive(CredentialSource::StoredKey, None);
        }
        let expected = checkpoint.clone();
        let mut encoded = String::new();
        encode_state(&mut encoded, &state)?;
        backend
            .session_commit(&disk.scope(), id.clone(), encoded.into_bytes(), Some(saved.revision))
            .await
            .map_err(|error| anyhow::anyhow!("publish authority fixture: {error:?}"))?;
        drop(backend);
        let provider = RecoveryProvider::new(&disk, Some(id.clone()), Reply::Answer);
        let failure = continue_core(&disk, &id, provider.clone())
            .await
            .expect_err("a current host route cannot adopt stored credential authority");
        assert!(
            failure
                .to_string()
                .contains("captured provider, model, and credential authority"),
            "{failure:?}"
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        assert_eq!(disk.state(&id).await?.recovery_checkpoint, Some(expected));
    }
    Ok(())
}

#[derive(Clone, Default)]
struct Input(Arc<InputState>);

#[derive(Default)]
struct InputState {
    bytes: Mutex<VecDeque<u8>>,
    closed: AtomicBool,
    waker: AtomicWaker,
}

impl Input {
    fn send(&self, frame: serde_json::Value) {
        let mut bytes = self.0.bytes.lock().unwrap();
        bytes.extend(frame.to_string().bytes());
        bytes.push_back(b'\n');
        drop(bytes);
        self.0.waker.wake();
    }
    fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
        self.0.waker.wake();
    }
}

impl IsTerminal for Input {
    fn is_terminal(&self) -> bool {
        false
    }
}
impl StdinStream for Input {
    fn async_stream(&self) -> Box<dyn AsyncRead + Send + Sync> {
        Box::new(self.clone())
    }
}
impl AsyncRead for Input {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        self.0.waker.register(cx.waker());
        let mut bytes = self.0.bytes.lock().unwrap();
        let count = buffer.remaining().min(bytes.len());
        if count > 0 {
            buffer.put_slice(&bytes.drain(..count).collect::<Vec<_>>());
            Poll::Ready(Ok(()))
        } else if self.0.closed.load(Ordering::SeqCst) {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
}

fn frames(output: &MemoryOutputPipe) -> anyhow::Result<Vec<serde_json::Value>> {
    let bytes = output.contents();
    // Only newline-terminated frames have been published by the ACP writer.
    let complete = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    Ok(std::str::from_utf8(&bytes[..complete])?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?)
}

async fn response(input: &Input, output: &MemoryOutputPipe, id: &str) -> anyhow::Result<serde_json::Value> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let frames = frames(output)?;
            if let Some(frame) = frames.iter().find(|frame| frame["id"] == id) {
                anyhow::ensure!(frame["error"].is_null(), "ACP {id}: {frame}");
                return Ok(frame.clone());
            }
            input.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("ACP {id} did not respond: {:?}", frames(output)))?
}

async fn continue_core(
    disk: &Disk,
    id: &str,
    provider: Arc<RecoveryProvider>,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let engine = engine()?;
    let component = Component::from_file(
        &engine,
        support::required_component("trogonai-core.wasm").expect("core component required"),
    )?;
    let input = Input::default();
    let output = MemoryOutputPipe::new(512 * 1024);
    let stderr = MemoryOutputPipe::new(128 * 1024);
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TROGONAI_AGENT_MAX_AGENT_STEPS", "4")
        .stdin(input.clone())
        .stdout(output.clone())
        .stderr(stderr)
        .build();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(disk.info())
        .with_tool_roles(disk.roles().await?);
    capabilities.check_tool_roles()?;
    let state = HostState::native_with_wasi(
        HostStores::in_memory().with_sessions(disk.backend().await?),
        capabilities,
        wasi,
    )
    .with_store_scope(disk.scope().new_session())
    .with_provider_service(support::host_provider_service(provider.clone()));
    state.admit_session_root(trogonai_harness_types::SessionId::new(id)?)?;
    let mut guest = store(&engine, state);
    let instance = core::Core::instantiate_async(&mut guest, &component, &core_linker(&engine)?).await?;
    let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
    guest
        .run_concurrent(async |a| {
            lifecycle
                .call_initialize(
                    a,
                    core::exports::trogonstack::trogonai::core_lifecycle::Initialization {
                        configuration: Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()),
                    },
                )
                .await
        })
        .await??
        .map_err(|e| anyhow::anyhow!("initialize: {e:?}"))?;
    let run = async {
        guest
            .run_concurrent(async |a| lifecycle.call_run(a).await)
            .await??
            .map_err(|e| anyhow::anyhow!("run: {e:?}"))?;
        guest
            .run_concurrent(async |a| lifecycle.call_shutdown(a).await)
            .await??
            .map_err(|e| anyhow::anyhow!("shutdown: {e:?}"))?;
        Ok::<_, anyhow::Error>(())
    };
    let client = async {
        input.send(
            serde_json::json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{"protocolVersion":1}}),
        );
        response(&input, &output, "init").await?;
        input.send(serde_json::json!({"jsonrpc":"2.0","id":"load","method":"session/load","params":{"sessionId":id}}));
        response(&input, &output, "load").await?;
        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            0,
            "load must not implicitly resume the checkpoint"
        );
        input.send(serde_json::json!({"jsonrpc":"2.0","id":"continued","method":"session/prompt","params":{"sessionId":id,"prompt":[],"_meta":{"trogonai":{"continueRecovery":true}}}}));
        response(&input, &output, "continued").await?;
        input.close();
        Ok::<_, anyhow::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(30), async { tokio::try_join!(run, client) }).await??;
    frames(&output)
}
