//! Built guests over canonical disk storage. Reopening handles and killing an
//! owned host process are separate acceptance cases; neither simulates power loss.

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
#[path = "support/wasm_restart_disk.rs"]
mod restart_disk;
mod support;

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use restart_disk::Disk;
use std::os::unix::process::ExitStatusExt;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{
    FinishReason, ModelId, ProviderCompletion, ProviderUsage, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{session_store, types};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    CommandResult, Disposition, Observation, PermissionChoice, SessionEvent, ToolOutcome, TurnOutcome,
};
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::CallError;
use trogonai_harness_wasmtime_host::tool_role::{ToolRoleCall, ToolRoleState, describe_and_call, load_tool_component};
use trogonai_harness_wasmtime_host::workspace_files::WorkspaceFileLimits;
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeSessionBackend, SessionBackend,
    StorageFuture, StoreScope, embed, embed_linker, engine, store,
};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, ResourceAny, Source, StreamConsumer, StreamResult};

const PROMPT: &str = "RESTART_PROMPT";
const ANSWER: &str = "RESTART_ANSWER";
const TARGET: &str = "effect.txt";
const EFFECT: &str = "published by the built write role";
const EXTERNAL: &str = "changed by the host after interruption";

enum Reply {
    Answer,
    Write,
    HoldAfterWrite(Option<PathBuf>),
    Hold(PathBuf),
}

struct Provider {
    reply: Reply,
    requests: Mutex<Vec<ProviderRequest>>,
    calls: AtomicUsize,
}

impl Provider {
    fn new(reply: Reply) -> Arc<Self> {
        Arc::new(Self {
            reply,
            requests: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        })
    }
}

fn held_body(marker: Option<PathBuf>) -> EventStream {
    let mut marker = marker;
    Box::pin(
        stream::iter([Ok(StreamEvent::Content("PARTIAL_RESTART_BODY".into()))]).chain(stream::poll_fn(move |_| {
            if let Some(path) = marker.take() {
                std::fs::write(path, "provider body reached Pending").expect("readiness marker");
            }
            Poll::Pending
        })),
    )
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
        let round = self.calls.fetch_add(1, Ordering::SeqCst);
        if round == 1 && matches!(self.reply, Reply::Write | Reply::HoldAfterWrite(_)) {
            let results: Vec<_> = request
                .messages
                .iter()
                .filter_map(|m| match m {
                    trogonai_harness_types::Message::ToolResult {
                        tool_call_id,
                        status,
                        content,
                        ..
                    } if tool_call_id.as_str() == "restart-write" => Some((status, content)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                results.iter().map(|(status, _)| *status).collect::<Vec<_>>(),
                [&ToolStatus::Success],
                "one successful mutation result must precede continuation: {results:?}"
            );
        }
        self.requests.lock().unwrap().push(request);
        match &self.reply {
            Reply::Hold(marker) => return Ok(held_body(Some(marker.clone()))),
            Reply::HoldAfterWrite(marker) if round > 0 => return Ok(held_body(marker.clone())),
            Reply::Write | Reply::HoldAfterWrite(_) if round == 0 => {
                return Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
                    ProviderCompletion {
                        tool_calls: vec![ToolCall::local(
                            ToolCallId::new("restart-write").unwrap(),
                            ToolName::new("write_file").unwrap(),
                            serde_json::json!({"path":TARGET,"content":EFFECT}).to_string(),
                        )],
                        finish_reason: Some(FinishReason::ToolCalls),
                        usage: exact_usage(),
                        ..Default::default()
                    },
                )))])));
            }
            _ => {}
        }
        Ok(Box::pin(stream::iter([
            Ok(StreamEvent::Content(ANSWER.into())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some(ANSWER.into()),
                finish_reason: Some(FinishReason::Stop),
                usage: exact_usage(),
                ..Default::default()
            }))),
        ])))
    }
}

fn exact_usage() -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(0),
        output_tokens: Some(0),
        ..Default::default()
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

struct Typed {
    guest: wasmtime::Store<HostState>,
    instance: embed::Embed,
    session: ResourceAny,
    id: String,
}

impl Typed {
    async fn open(disk: &Disk, backend: Arc<dyn SessionBackend>, provider: Arc<Provider>) -> anyhow::Result<Self> {
        let engine = engine()?;
        let component = Component::from_file(&engine, support::required_component("trogonai-embed.wasm"))?;
        Self::open_component(disk, backend, provider, engine, component).await
    }

    async fn open_precompiled(
        disk: &Disk,
        backend: Arc<dyn SessionBackend>,
        provider: Arc<Provider>,
        component_digest: &str,
    ) -> anyhow::Result<Self> {
        let engine = engine()?;
        let component = support::load_embed_for_worker(&engine, &disk.root, component_digest)?;
        Self::open_component(disk, backend, provider, engine, component).await
    }

    async fn open_component(
        disk: &Disk,
        backend: Arc<dyn SessionBackend>,
        provider: Arc<Provider>,
        engine: wasmtime::Engine,
        component: Component,
    ) -> anyhow::Result<Self> {
        let capabilities = NativeCapabilityOptions::default()
            .with_workspace_info(disk.info())
            .with_tool_roles(disk.roles().await?);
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
            support::HANG_GUARD,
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

    async fn drive(&mut self, action: Action) -> anyhow::Result<Vec<SessionEvent>> {
        let agent = self.instance.trogonstack_trogonai_agent();
        let session = self.session;
        let events = self
            .guest
            .run_concurrent(async |a| agent.session().call_events(a, session, None).await)
            .await??
            .map_err(|e| anyhow::anyhow!("events: {e:?}"))?;
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        events.pipe(&mut self.guest, Forward(send))?;
        tokio::time::timeout(support::HANG_GUARD, self.guest.run_concurrent(async |a| {
            let mut all = Vec::new();
            let mut permission = None;
            while let Some(event) = receive.recv().await {
                if let Observation::PermissionRequested(ref p) = event.event {
                    assert!(permission.replace(p.request_id).is_none(), "no duplicate approval request");
                    assert_eq!(p.tool_name, "write_file");
                    assert_eq!(p.call_id, "restart-write");
                    if matches!(action, Action::CancelBeforeApproval) {
                        let receipt = agent.session().call_cancel(a, session, "cancel".into()).await?;
                        assert_eq!(receipt.disposition, Disposition::Accepted);
                    } else {
                        for _ in 0..2 {
                            let receipt = agent.session().call_respond_permission(a, session, "allow".into(), p.request_id, PermissionChoice::AllowOnce).await?;
                            assert_eq!(receipt.disposition, Disposition::Accepted);
                        }
                        let changed = agent.session().call_respond_permission(a, session, "allow".into(), p.request_id, PermissionChoice::RejectOnce).await?;
                        assert_eq!(changed.disposition, Disposition::Rejected, "approval retry identity binds the choice");
                    }
                }
                if matches!(event.event, Observation::ToolFinished(ref t) if t.call_id == "restart-write" && t.outcome == ToolOutcome::Completed)
                    && matches!(action, Action::CancelAfterPublication) {
                    let receipt = agent.session().call_cancel(a, session, "cancel-published".into()).await?;
                    assert_eq!(receipt.disposition, Disposition::Accepted);
                }
                all.push(event);
            }
            assert!(permission.is_some(), "the journey must reach a real approval before testing its answer or cancellation");
            if let Some(permission) = permission {
                let stale = agent.session().call_respond_permission(a, session, "late-approval".into(), permission, PermissionChoice::AllowOnce).await?;
                assert_eq!(stale.disposition, Disposition::Rejected, "a new command must not reuse expired authority");
            }
            Ok::<_, anyhow::Error>(all)
        })).await??
    }
}

#[derive(Clone, Copy)]
enum Action {
    Allow,
    CancelBeforeApproval,
    CancelAfterPublication,
}

fn user_count(state: &DurableSessionState, text: &str) -> usize {
    state
        .history
        .turns()
        .iter()
        .filter(|t| {
            t.user()
                .is_some_and(|u| support::runtime_note::without_note(&u.text) == text)
        })
        .count()
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn duplicate_approval_and_prompt_retries_publish_one_disk_mutation_across_fresh_handles() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Provider::new(Reply::Write);
    let backend = disk.backend().await?;
    let weak = Arc::downgrade(&backend);
    let mut typed = Typed::open(&disk, backend, provider.clone()).await?;
    assert_eq!(typed.prompt(PROMPT).await?.disposition, Disposition::Pending);
    let events = typed.drive(Action::Allow).await?;
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event, Observation::TurnFinished(TurnOutcome::Completed)))
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(&e.event, Observation::ToolFinished(t) if t.call_id == "restart-write"))
            .count(),
        1
    );
    let receipt = typed.finished().await?;
    assert_eq!(receipt.disposition, Disposition::Accepted);
    assert!(receipt.message.is_none(), "{receipt:?}");
    assert_eq!(
        std::fs::read_to_string(disk.workspace.join(TARGET))?,
        EFFECT,
        "the approved role must publish its actual file before retry testing"
    );
    std::fs::write(disk.workspace.join(TARGET), EXTERNAL)?;
    assert_eq!(typed.prompt(PROMPT).await?.disposition, Disposition::Accepted);
    assert_eq!(typed.prompt("changed input").await?.disposition, Disposition::Rejected);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    let id = typed.id.clone();
    drop(typed);
    assert!(
        weak.upgrade().is_none(),
        "fresh handles must release the original backend"
    );
    let persisted = disk.state(&id).await?;
    assert_eq!(user_count(&persisted, PROMPT), 1);
    let resumed = Provider::new(Reply::Answer);
    restart_disk::reopen_core(&disk, &id, resumed.clone(), Some("AFTER_REOPEN")).await?;
    assert_eq!(
        std::fs::read_to_string(disk.workspace.join(TARGET))?,
        EXTERNAL,
        "neither command retry nor load may redispatch the published write"
    );
    assert_eq!(resumed.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        resumed.requests.lock().unwrap()[0]
            .messages
            .iter()
            .filter(|m| matches!(m, trogonai_harness_types::Message::User { content, .. } if support::runtime_note::without_note(content) == PROMPT))
            .count(),
        1
    );
    assert_eq!(user_count(&disk.state(&id).await?, "AFTER_REOPEN"), 1);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn cancellation_before_approval_survives_reopen_without_grant_or_mutation() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Provider::new(Reply::Write);
    let mut typed = Typed::open(&disk, disk.backend().await?, provider.clone()).await?;
    typed.prompt(PROMPT).await?;
    let events = typed.drive(Action::CancelBeforeApproval).await?;
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event, Observation::TurnFinished(TurnOutcome::Interrupted))),
        "cancellation observations: {events:#?}"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert!(!disk.workspace.join(TARGET).exists());
    let id = typed.id.clone();
    drop(typed);
    let before = disk.state(&id).await?;
    assert_eq!(user_count(&before, PROMPT), 1);
    let resumed = Provider::new(Reply::Answer);
    restart_disk::reopen_core(&disk, &id, resumed.clone(), None).await?;
    assert_eq!(resumed.calls.load(Ordering::SeqCst), 0, "load must not start work");
    assert!(!disk.workspace.join(TARGET).exists());
    assert_eq!(disk.state(&id).await?, before);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn cancelling_after_publication_keeps_the_effect_and_reopen_never_replays_it() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Provider::new(Reply::HoldAfterWrite(None));
    let mut typed = Typed::open(&disk, disk.backend().await?, provider.clone()).await?;
    typed.prompt(PROMPT).await?;
    let events = typed.drive(Action::CancelAfterPublication).await?;
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event, Observation::TurnFinished(TurnOutcome::Interrupted)))
    );
    assert_eq!(
        std::fs::read_to_string(disk.workspace.join(TARGET))?,
        EFFECT,
        "cancellation must not roll back a published mutation"
    );
    let id = typed.id.clone();
    drop(typed);
    std::fs::write(disk.workspace.join(TARGET), EXTERNAL)?;
    let persisted = disk.state(&id).await?;
    assert_eq!(user_count(&persisted, PROMPT), 1);
    let resumed = Provider::new(Reply::Answer);
    restart_disk::reopen_core(&disk, &id, resumed.clone(), None).await?;
    assert_eq!(resumed.calls.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read_to_string(disk.workspace.join(TARGET))?, EXTERNAL);
    Ok(())
}

struct LostCommitAck {
    native: Arc<NativeSessionBackend>,
    injected: AtomicBool,
}

impl SessionBackend for LostCommitAck {
    fn session_load(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, session_store::SessionError>> {
        self.native.session_load(scope, id)
    }
    fn session_commit(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
        revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, session_store::SessionError>> {
        let committed_answer = restart_disk::decode(&value).is_ok_and(|state| {
            state
                .history
                .turns()
                .iter()
                .any(|t| matches!(t, HistoryTurn::Assistant(a) if a.assistant == ANSWER))
        });
        let operation = self.native.session_commit(scope, id, value, revision);
        Box::pin(async move {
            let result = operation.await?;
            if committed_answer && !self.injected.swap(true, Ordering::SeqCst) {
                return Err(session_store::SessionError::Unavailable);
            }
            Ok(result)
        })
    }
    fn session_list(
        &self,
        scope: &StoreScope,
    ) -> StorageFuture<'_, Result<Vec<session_store::SessionMetadata>, session_store::SessionError>> {
        self.native.session_list(scope)
    }
    fn session_remove(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        self.native.session_remove(scope, id)
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn lost_disk_commit_ack_refuses_same_identity_retry_and_recovers_the_published_answer_once() -> anyhow::Result<()>
{
    let disk = Disk::new()?;
    let fault = Arc::new(LostCommitAck {
        native: disk.backend().await?,
        injected: AtomicBool::new(false),
    });
    let provider = Provider::new(Reply::Answer);
    let mut typed = Typed::open(&disk, fault.clone(), provider.clone()).await?;
    typed.prompt(PROMPT).await?;
    let failed = typed.finished().await?;
    assert!(
        fault.injected.load(Ordering::SeqCst),
        "the real disk commit must precede lost acknowledgement"
    );
    assert_eq!(
        failed.disposition,
        Disposition::Rejected,
        "an uncertain commit must not be acknowledged: {failed:?}"
    );
    assert_eq!(typed.prompt(PROMPT).await?.disposition, Disposition::Rejected);
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1,
        "retry may not issue another provider request"
    );
    let id = typed.id.clone();
    drop(typed);
    drop(fault);
    let saved = disk.state(&id).await?;
    assert_eq!(user_count(&saved, PROMPT), 1);
    assert_eq!(
        saved
            .history
            .turns()
            .iter()
            .filter(|t| matches!(t, HistoryTurn::Assistant(a) if a.assistant == ANSWER))
            .count(),
        1
    );
    let resumed = Provider::new(Reply::Answer);
    restart_disk::reopen_core(&disk, &id, resumed.clone(), None).await?;
    assert_eq!(resumed.calls.load(Ordering::SeqCst), 0);
    assert_eq!(disk.state(&id).await?, saved);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-write-tool.wasm")]
#[tokio::test]
async fn cancellation_after_staging_and_before_publication_aborts_the_built_write_role() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let engine = engine()?;
    let component = load_tool_component(&engine, support::required_component("trogonai-write-tool.wasm"))?;
    let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
    state.files.admit("main", &disk.workspace)?;
    let cancel = state.cancellation();
    let staged = Arc::new(AtomicUsize::new(0));
    let observed = staged.clone();
    let state = state.with_mutation_policy(move |preview| {
        assert!(!preview.truncated);
        observed.fetch_add(1, Ordering::SeqCst);
        cancel.cancel();
        true
    });
    let run = describe_and_call(
        &engine,
        &component,
        state,
        ToolRoleCall {
            session: "stage-cancel".into(),
            turn: 1,
            call: "staged-write".into(),
            workspaces: vec!["main".into()],
            max_input_bytes: 64 * 1024,
            max_result_bytes: 1024 * 1024,
            deadline_after: Some(Duration::from_secs(10)),
            name: "write_file".into(),
            input_json: serde_json::json!({"path":TARGET,"content":EFFECT}).to_string(),
        },
    )
    .await?;
    assert_eq!(
        staged.load(Ordering::SeqCst),
        1,
        "the host callback must observe an actual staged mutation"
    );
    assert!(
        matches!(run.outcome, Err(CallError::Cancelled)),
        "cancellation before publication must refuse the effect: {:?}",
        run.outcome
    );
    assert!(
        !disk.workspace.join(TARGET).exists(),
        "cancellation occurred before the atomic publication, not inside a synchronous syscall"
    );
    assert_eq!(run.state.files.staged_change_count(), 0);
    assert_eq!(run.state.files.open_file_count(), 0);
    assert_eq!(
        std::fs::read_dir(&disk.workspace)?.count(),
        0,
        "no staging file may remain"
    );
    Ok(())
}

const WORKER_ROOT: &str = "TROGONAI_AGENT_WASM_RESTART_WORKER_ROOT";
const WORKER_EFFECT: &str = "TROGONAI_AGENT_WASM_RESTART_WORKER_EFFECT";

#[test]
fn restart_subprocess_worker() -> anyhow::Result<()> {
    let Some(root) = std::env::var_os(WORKER_ROOT).map(PathBuf::from) else {
        return Ok(());
    };
    let disk = std::mem::ManuallyDrop::new(Disk {
        workspace: root.join("workspace"),
        root,
    });
    let component_digest = std::env::var(support::WORKER_COMPONENT_DIGEST_ENV)?;
    let after_effect = std::env::var_os(WORKER_EFFECT).is_some();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let ready = disk.root.join("ready");
            let provider = Provider::new(if after_effect {
                Reply::HoldAfterWrite(Some(ready))
            } else {
                Reply::Hold(ready)
            });
            let mut typed = Typed::open_precompiled(&disk, disk.backend().await?, provider, &component_digest).await?;
            std::fs::write(disk.root.join("session-id"), &typed.id)?;
            assert_eq!(typed.prompt(PROMPT).await?.disposition, Disposition::Pending);
            if after_effect {
                typed.drive(Action::Allow).await?;
                anyhow::bail!("the child must remain in the provider body until its owner kills it");
            }
            typed
                .guest
                .run_concurrent(async |_| std::future::pending::<()>().await)
                .await?;
            anyhow::bail!("the held body unexpectedly ended")
        })
}

struct OwnedChild(std::process::Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn kill_owned_guest(after_effect: bool) -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let component_digest = support::precompile_embed_for_worker(&disk.root)?;
    let log = std::fs::File::create(disk.root.join("worker.log"))?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .args(["--exact", "restart_subprocess_worker", "--nocapture"])
        .env(WORKER_ROOT, &disk.root)
        .env(support::WORKER_COMPONENT_DIGEST_ENV, &component_digest)
        .env_remove(WORKER_EFFECT)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    if after_effect {
        command.env(WORKER_EFFECT, "1");
    }
    let mut child = OwnedChild(command.spawn()?);
    tokio::time::timeout(support::HANG_GUARD, async {
        while !disk.root.join("ready").is_file() {
            if let Some(exit) = child.0.try_wait()? {
                anyhow::bail!(
                    "owned worker exited before body readiness: {exit}; {}",
                    std::fs::read_to_string(disk.root.join("worker.log"))?
                );
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let id = std::fs::read_to_string(disk.root.join("session-id"))?;
    if after_effect {
        assert_eq!(std::fs::read_to_string(disk.workspace.join(TARGET))?, EFFECT);
    }
    child.0.kill()?;
    let exit = child.0.wait()?;
    assert!(!exit.success());
    #[cfg(unix)]
    {
        assert_eq!(
            exit.signal(),
            Some(9),
            "this must be an owned process kill, not a graceful handle reopen"
        );
    }
    let before = disk.state(&id).await?;
    assert_eq!(
        user_count(&before, PROMPT)
            + usize::from(
                before
                    .recovery_checkpoint
                    .as_ref()
                    .is_some_and(|c| c.user.text == PROMPT)
            ),
        1,
        "an interrupted accepted prompt must exist exactly once in canonical state"
    );
    if after_effect {
        std::fs::write(disk.workspace.join(TARGET), EXTERNAL)?;
    }
    let resumed = Provider::new(Reply::Answer);
    restart_disk::reopen_core(&disk, &id, resumed.clone(), None).await?;
    assert_eq!(
        resumed.calls.load(Ordering::SeqCst),
        0,
        "restoring interrupted state may not silently start a provider or redispatch a tool"
    );
    assert_eq!(disk.state(&id).await?, before);
    if after_effect {
        assert_eq!(
            std::fs::read_to_string(disk.workspace.join(TARGET))?,
            EXTERNAL,
            "the uncertain write must neither replay nor roll back"
        );
    } else {
        assert!(!disk.workspace.join(TARGET).exists());
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn owned_process_kill_preserves_interrupted_prompt_without_implicit_restart() -> anyhow::Result<()> {
    kill_owned_guest(false).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn owned_process_kill_after_publication_preserves_the_effect_without_replay() -> anyhow::Result<()> {
    kill_owned_guest(true).await
}
