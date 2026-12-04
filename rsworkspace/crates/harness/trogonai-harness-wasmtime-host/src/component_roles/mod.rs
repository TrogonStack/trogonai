//! Explicitly admitted component roles with bounded stores and no ambient I/O.

/// Deterministic lifecycle hooks.
pub mod hook;
/// Canonical native hook runtime registration.
pub mod hook_native;
/// In-process server components with request callbacks.
pub mod mcp;
/// Admitted credential-free provider components.
pub mod provider;

use std::path::Path;
use std::time::{Duration, Instant};

use trogonai_harness_host::CancelToken;
use wasmtime::component::Component;
use wasmtime::{Engine, Store, StoreLimits, StoreLimitsBuilder, UpdateDeadline};

use crate::{ComponentRole, EPOCH_TICK, EpochTicker, load_role_component};

/// Host policy for a role instance. Zero capacities and deadlines are refused.
#[derive(Clone, Copy, Debug)]
pub struct RoleLimits {
    /// Per-memory byte ceiling.
    pub memory_bytes: usize,
    /// Maximum retained output bytes for an operation.
    pub output_bytes: usize,
    /// Maximum output frames and callback invocations per operation.
    pub frames: usize,
    /// Maximum retained interactive continuations per connection.
    pub continuations: usize,
    /// Maximum live subscriptions per connection.
    pub subscriptions: usize,
    /// Wall-clock deadline for one operation, including host waits.
    pub timeout: Duration,
}

impl Default for RoleLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 128 << 20,
            output_bytes: 8 << 20,
            frames: 1024,
            continuations: 16,
            subscriptions: 4,
            timeout: Duration::from_secs(10),
        }
    }
}

impl RoleLimits {
    fn validate(self) -> anyhow::Result<Self> {
        anyhow::ensure!(
            self.memory_bytes > 0
                && self.output_bytes > 0
                && self.frames > 0
                && self.continuations > 0
                && self.subscriptions > 0
                && !self.timeout.is_zero(),
            "role capacities and timeout must be nonzero"
        );
        Ok(self)
    }
}

struct BaseState {
    memory: StoreLimits,
    policy: RoleLimits,
    cancel: CancelToken,
    deadline: Instant,
}

impl BaseState {
    fn new(policy: RoleLimits, cancel: CancelToken) -> anyhow::Result<Self> {
        let policy = policy.validate()?;
        Ok(Self {
            memory: StoreLimitsBuilder::new()
                .memory_size(policy.memory_bytes)
                .table_elements(1 << 16)
                .instances(16)
                .tables(16)
                .memories(4)
                .build(),
            policy,
            cancel,
            deadline: Instant::now() + policy.timeout,
        })
    }

    fn start(&mut self) {
        self.deadline = Instant::now() + self.policy.timeout;
    }
}

trait RoleState: Send + 'static {
    fn base(&mut self) -> &mut BaseState;
}

struct Runtime<T: RoleState> {
    store: Store<T>,
    _ticker: EpochTicker,
}

impl<T: RoleState> Runtime<T> {
    fn new(engine: &Engine, state: T) -> Self {
        let mut store = Store::new(engine, state);
        store.limiter(|state| &mut state.base().memory);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|mut store| {
            let base = store.data_mut().base();
            if base.cancel.is_cancelled() {
                return Err(wasmtime::Error::msg("role cancelled"));
            }
            if Instant::now() >= base.deadline {
                return Err(wasmtime::Error::msg("role deadline exceeded"));
            }
            Ok(UpdateDeadline::Yield(1))
        });
        Self {
            store,
            _ticker: EpochTicker::start(engine, EPOCH_TICK),
        }
    }
}

async fn bounded<T>(
    timeout: Duration,
    cancel: CancelToken,
    future: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => anyhow::bail!("role cancelled"),
        result = tokio::time::timeout(timeout, future) => {
            result.map_err(|_| anyhow::anyhow!("role deadline exceeded"))?
        }
    }
}

fn load(
    engine: &Engine,
    path: &Path,
    role: ComponentRole,
    imports: &[&str],
    export: &str,
) -> anyhow::Result<Component> {
    let version = crate::supported_version(role.package())
        .ok_or_else(|| anyhow::anyhow!("{role:?} has no supported contract version"))?;
    let component = load_role_component(engine, path, role, role.package(), version)?;
    for (name, _) in component.component_type().imports(engine) {
        anyhow::ensure!(imports.contains(&name), "unsupported {role:?} world import `{name}`");
    }
    let exports = component
        .component_type()
        .exports(engine)
        .map(|(name, _)| name.to_owned())
        .collect::<Vec<_>>();
    anyhow::ensure!(exports == [export], "unsupported {role:?} world exports: {exports:?}");
    Ok(component)
}

fn json_object(value: &str, max: usize) -> anyhow::Result<()> {
    anyhow::ensure!(value.len() <= max, "JSON exceeds role byte limit");
    anyhow::ensure!(
        serde_json::from_str::<serde_json::Value>(value)?.is_object(),
        "JSON object required"
    );
    Ok(())
}

struct Collector<T> {
    items: Vec<T>,
    bytes: usize,
    limits: RoleLimits,
    error: Option<anyhow::Error>,
    done: Option<tokio::sync::oneshot::Sender<anyhow::Result<Vec<T>>>>,
}

impl<T: wasmtime::component::Lift + Send + Unpin + std::fmt::Debug + 'static, D: 'static>
    wasmtime::component::StreamConsumer<D> for Collector<T>
{
    type Item = T;
    fn poll_consume(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        store: wasmtime::StoreContextMut<D>,
        mut source: wasmtime::component::Source<'_, T>,
        finish: bool,
    ) -> std::task::Poll<wasmtime::Result<wasmtime::component::StreamResult>> {
        let mut buffer = Vec::with_capacity(1);
        source.read(store, &mut buffer)?;
        for item in buffer {
            self.bytes = self.bytes.saturating_add(format!("{item:?}").len());
            if self.items.len() >= self.limits.frames || self.bytes > self.limits.output_bytes {
                self.error = Some(anyhow::anyhow!("role stream exceeds frame or byte capacity"));
                return std::task::Poll::Ready(Ok(wasmtime::component::StreamResult::Dropped));
            }
            self.items.push(item);
        }
        std::task::Poll::Ready(Ok(if finish {
            wasmtime::component::StreamResult::Dropped
        } else {
            wasmtime::component::StreamResult::Completed
        }))
    }
}
impl<T> Drop for Collector<T> {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let result = self
                .error
                .take()
                .map_or_else(|| Ok(std::mem::take(&mut self.items)), Err);
            let _ = done.send(result);
        }
    }
}

async fn collect<T: wasmtime::component::Lift + Send + Sync + Unpin + std::fmt::Debug + 'static, D: Send + 'static>(
    store: &mut Store<D>,
    stream: wasmtime::component::StreamReader<T>,
    limits: RoleLimits,
) -> anyhow::Result<Vec<T>> {
    let (done, receive) = tokio::sync::oneshot::channel();
    stream.pipe(
        &mut *store,
        Collector {
            items: Vec::new(),
            bytes: 0,
            limits,
            error: None,
            done: Some(done),
        },
    )?;
    store.run_concurrent(async |_| receive.await).await??
}

pub(crate) fn validate_role_world(engine: &Engine, component: &Component, role: ComponentRole) -> anyhow::Result<()> {
    let (imports, export): (&[&str], &str) = match role {
        ComponentRole::Tool => return Ok(()),
        ComponentRole::Hook => (hook::HOOK_IMPORTS, hook::HOOK_EXPORT),
        ComponentRole::Provider => (
            &[
                "trogonstack:trogonai-provider/types@0.1.0",
                "trogonstack:trogonai-provider/provider-admission@0.1.0",
                "trogonstack:trogonai-invocation/types@0.1.0",
                "trogonstack:trogonai-invocation/invocation-context@0.1.0",
            ],
            "trogonstack:trogonai-provider/provider@0.1.0",
        ),
        ComponentRole::McpServer => (
            &[
                "trogonstack:trogonai-mcp/types@0.2.0",
                "trogonstack:trogonai-mcp/client@0.2.0",
                "trogonstack:trogonai-mcp/server-callbacks@0.2.0",
            ],
            "trogonstack:trogonai-mcp/server-next@0.2.0",
        ),
        ComponentRole::LanguageServer => (
            &[
                "wasi:clocks/types@0.3.0",
                "wasi:clocks/monotonic-clock@0.3.0",
                "wasi:clocks/system-clock@0.3.0",
                "trogonstack:trogonai-tool/types@0.2.0",
                "trogonstack:trogonai-tool/execution-values@0.2.0",
                "trogonstack:trogonai-tool/process@0.2.0",
                "trogonstack:trogonai-tool/workspace-read@0.2.0",
                "trogonstack:trogonai-lsp/types@0.1.0",
            ],
            "trogonstack:trogonai-lsp/language-services@0.1.0",
        ),
    };
    for (name, _) in component.component_type().imports(engine) {
        anyhow::ensure!(imports.contains(&name), "unsupported {role:?} world import `{name}`");
    }
    let exports = component
        .component_type()
        .exports(engine)
        .map(|(name, _)| name.to_owned())
        .collect::<Vec<_>>();
    anyhow::ensure!(exports == [export], "unsupported {role:?} world exports: {exports:?}");
    Ok(())
}
