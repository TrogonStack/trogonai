//! Runs the `hosted-acp` guest: one externally managed turn whose guest gets
//! standard streams, clocks, entropy and one pinned model route.
//!
//! The host keeps the credential and the destination, and sends a request only
//! against an approval it saw the client give; see [`admission`]. Nothing here
//! falls back to the native launcher: a guest that cannot start is an error.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

mod admission;
mod constants;
mod hooks;
mod limits;
mod model;
mod streams;

use std::path::Path;
use std::sync::Arc;

use anyhow::Context as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;
use trogonai_harness_tool_roles::{load_component_bytes, metered_engine};
use wasmtime::component::{HasSelf, Linker, ResourceTable};
use wasmtime::{Engine, Store, StoreLimits};
use wasmtime_wasi::cli::{WasiCli, WasiCliView};
use wasmtime_wasi::clocks::{WasiClocks, WasiClocksView};
use wasmtime_wasi::p3::bindings as wasi;
use wasmtime_wasi::random::{WasiRandom, WasiRandomView};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::{ResourceBudget, lifecycle_step, settle_lifecycle};
use admission::Admission;
pub use hooks::HostedHook;
pub use limits::HostedLimits;
pub use model::{HostedModel, UnusableCredentialError};
use streams::{ClientInput, ClientOutput};

#[allow(missing_docs)]
mod bindings;

/// Everything the guest's store can reach.
struct HostedState {
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    model: Arc<HostedModel>,
    hook: Option<HostedHook>,
    admission: Arc<Admission>,
    deadline: Instant,
}

impl WasiView for HostedState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// Serves one ACP connection over this process's standard streams.
///
/// # Errors
/// Returns why the guest could not be loaded, started or run to completion.
pub async fn run_hosted_stdio(component: &Path, registry: Vec<u8>, model: HostedModel) -> anyhow::Result<()> {
    run_hosted_stdio_with_limits(component, registry, model, HostedLimits::default()).await
}

/// Serves one ACP connection on standard streams with host-selected budgets.
///
/// # Errors
/// Returns a loading, execution or budget error without restarting the guest.
pub async fn run_hosted_stdio_with_limits(
    component: &Path,
    registry: Vec<u8>,
    model: HostedModel,
    limits: HostedLimits,
) -> anyhow::Result<()> {
    run_hosted_stdio_with_hook(component, registry, model, limits, None).await
}

/// Serves one connection with an optional host-owned lifecycle hook.
///
/// # Errors
/// Fails before serving a turn if a selected hook cannot reach the guest.
pub async fn run_hosted_stdio_with_hook(
    component: &Path,
    registry: Vec<u8>,
    model: HostedModel,
    limits: HostedLimits,
    hook: Option<HostedHook>,
) -> anyhow::Result<()> {
    run_hosted_with_hook(
        component,
        registry,
        model,
        wasmtime_wasi::cli::stdin(),
        wasmtime_wasi::cli::stdout(),
        limits,
        hook,
    )
    .await
}

/// Serves one ACP connection over `input` and `output`.
///
/// `registry` is the provider registry the guest configures its protocol from.
/// It reaches the guest verbatim, so it must name credentials, never hold them.
///
/// # Errors
/// Returns why the guest could not be loaded, started or run to completion. A
/// component that imports anything outside the `hosted-acp` world is refused.
pub async fn run_hosted(
    component: &Path,
    registry: Vec<u8>,
    model: HostedModel,
    input: impl AsyncRead + Send + Sync + Unpin + 'static,
    output: impl AsyncWrite + Send + Sync + Unpin + 'static,
) -> anyhow::Result<()> {
    run_hosted_with_limits(component, registry, model, input, output, HostedLimits::default()).await
}

/// Serves one ACP connection with a single budget across all guest calls.
///
/// Requires a Tokio runtime with time enabled. Reading and compiling the
/// component precede the deadline. Expiration drops the store and pending
/// host requests. A request already sent may have reached its destination.
///
/// # Errors
/// Returns a loading, execution or budget error without restarting the guest.
pub async fn run_hosted_with_limits(
    component: &Path,
    registry: Vec<u8>,
    model: HostedModel,
    input: impl AsyncRead + Send + Sync + Unpin + 'static,
    output: impl AsyncWrite + Send + Sync + Unpin + 'static,
    limits: HostedLimits,
) -> anyhow::Result<()> {
    run_hosted_with_hook(component, registry, model, input, output, limits, None).await
}

/// Serves an admitted guest and hook using separate Wasmtime stores.
///
/// # Errors
/// Refuses guests without all hook imports when a hook is selected. Otherwise
/// the same errors as [`run_hosted_with_limits`] apply.
pub async fn run_hosted_with_hook(
    component: &Path,
    registry: Vec<u8>,
    model: HostedModel,
    input: impl AsyncRead + Send + Sync + Unpin + 'static,
    output: impl AsyncWrite + Send + Sync + Unpin + 'static,
    limits: HostedLimits,
    hook: Option<HostedHook>,
) -> anyhow::Result<()> {
    let engine = metered_engine()?;
    let bytes = std::fs::read(component).with_context(|| format!("reading {}", component.display()))?;
    // Wasmtime would parse anything else as text and quote it in its error.
    anyhow::ensure!(
        bytes.starts_with(b"\0asm"),
        "{} is not a WebAssembly binary",
        component.display()
    );
    let component = load_component_bytes(&engine, &component.display().to_string(), &bytes)?;
    if hook.is_some() {
        hooks::require_bridge(&engine, &component)?;
    }
    let linker = linker(&engine)?;
    let admission = Arc::new(Admission::default());
    let deadline = limits.deadline()?;
    let state = HostedState {
        wasi: WasiCtxBuilder::new()
            .stdin(ClientInput::new(input, Arc::clone(&admission)))
            .stdout(ClientOutput::new(output, Arc::clone(&admission)))
            .build(),
        table: ResourceTable::new(),
        limits: ResourceBudget::default().store_limits(),
        model: Arc::new(model),
        hook,
        admission,
        deadline,
    };
    let mut store = Store::new(&engine, state);
    store.limiter(|state| &mut state.limits);
    limits.configure(&mut store)?;
    limits::drive(deadline, async {
        let instance = bindings::HostedAcp::instantiate_async(&mut store, &component, &linker).await?;
        let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
        let options = bindings::exports::trogonstack::trogonai::core_lifecycle::Initialization {
            configuration: Some(registry),
        };
        lifecycle_step(
            store
                .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
                .await,
            "hosted initialize",
        )?;
        let ran = store
            .run_concurrent(async |accessor| lifecycle.call_run(accessor).await)
            .await;
        let trapped = matches!(&ran, Err(_) | Ok(Err(_)));
        let ran = lifecycle_step(ran, "hosted run");
        if trapped {
            return ran;
        }
        let shut_down = lifecycle_step(
            store
                .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
                .await,
            "hosted shutdown",
        );
        settle_lifecycle(ran, shut_down)
    })
    .await
}

/// Links the `hosted-acp` world and nothing else, so a component that asks for
/// a network, a filesystem, the environment or any agent service cannot start.
fn linker(engine: &Engine) -> anyhow::Result<Linker<HostedState>> {
    let mut linker = Linker::new(engine);
    wasi::cli::stdin::add_to_linker::<_, WasiCli>(&mut linker, HostedState::cli)?;
    wasi::cli::stdout::add_to_linker::<_, WasiCli>(&mut linker, HostedState::cli)?;
    wasi::clocks::types::add_to_linker::<_, WasiClocks>(&mut linker, HostedState::clocks)?;
    wasi::clocks::system_clock::add_to_linker::<_, WasiClocks>(&mut linker, HostedState::clocks)?;
    wasi::clocks::monotonic_clock::add_to_linker::<_, WasiClocks>(&mut linker, HostedState::clocks)?;
    wasi::random::random::add_to_linker::<_, WasiRandom>(&mut linker, HostedState::random)?;
    bindings::trogonstack::trogonai::hosted_model::add_to_linker::<_, HasSelf<HostedState>>(&mut linker, |state| {
        state
    })?;
    bindings::trogonstack::trogonai::hosted_hooks::add_to_linker::<_, HasSelf<HostedState>>(&mut linker, |state| {
        state
    })?;
    Ok(linker)
}
