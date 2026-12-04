use std::collections::VecDeque;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::task::AtomicWaker;
use tokio::io::{AsyncRead, ReadBuf};
use trogonai_harness_session::DecodeLimits;
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::durable_state_codec::decode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeSessionBackend, NativeToolRoles,
    SessionBackend, StoreScope, ToolComponentPath, core, core_linker, engine, store,
};
use wasmtime::component::Component;
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

pub struct Disk {
    pub root: PathBuf,
    pub workspace: PathBuf,
}

impl Disk {
    pub fn new() -> anyhow::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "trogonai-wasm-restart-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace)?;
        Ok(Self {
            root: root.canonicalize()?,
            workspace: workspace.canonicalize()?,
        })
    }

    pub fn scope(&self) -> StoreScope {
        StoreScope::isolated(WorkspaceRoot::new(&self.workspace.to_string_lossy()).unwrap())
    }

    pub fn info(&self) -> WorkspaceInfo {
        let root = self.workspace.to_string_lossy().into_owned();
        WorkspaceInfo {
            root: root.clone(),
            cwd: root,
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: false,
            permission: CommandPermission::Prompt,
        }
    }

    pub async fn backend(&self) -> anyhow::Result<Arc<NativeSessionBackend>> {
        super::native_image_disk::backend(&self.root, &self.workspace).await
    }

    pub async fn roles(&self) -> anyhow::Result<Arc<NativeToolRoles>> {
        Ok(Arc::new(
            NativeToolRoles::load(
                &[ToolComponentPath::new(
                    super::support::required_component("trogonai-write-tool.wasm").expect("write component required"),
                )?],
                Some(&self.workspace),
            )
            .await?,
        ))
    }

    pub async fn state(&self, id: &str) -> anyhow::Result<DurableSessionState> {
        let saved = self
            .backend()
            .await?
            .session_load(&self.scope(), id.into())
            .await
            .map_err(|e| anyhow::anyhow!("disk load: {e:?}"))?
            .ok_or_else(|| anyhow::anyhow!("missing session"))?;
        decode(&saved.value)
    }
}

pub fn decode(bytes: &[u8]) -> anyhow::Result<DurableSessionState> {
    let text = std::str::from_utf8(bytes)?;
    let envelope: serde_json::Value = serde_json::from_str(text)?;
    let text = envelope
        .get("state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(text);
    Ok(decode_state(text, DecodeLimits::default())?)
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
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

pub async fn reopen_core(
    disk: &Disk,
    id: &str,
    provider: Arc<dyn HostProviderBackend>,
    prompt: Option<&str>,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let engine = engine()?;
    let component = Component::from_file(
        &engine,
        super::support::required_component("trogonai-core.wasm").expect("core component required"),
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
    .with_provider_service(super::support::host_provider_service(provider));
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
        if let Some(text) = prompt {
            input.send(serde_json::json!({"jsonrpc":"2.0","id":"continued","method":"session/prompt","params":{"sessionId":id,"prompt":[{"type":"text","text":text}]}}));
            response(&input, &output, "continued").await?;
        }
        input.close();
        Ok::<_, anyhow::Error>(())
    };
    tokio::time::timeout(Duration::from_secs(30), async { tokio::try_join!(run, client) }).await??;
    frames(&output)
}
