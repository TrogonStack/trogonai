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
mod policy;
mod streams;

use std::path::Path;
use std::sync::Arc;

use anyhow::Context as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;
use trogonai_harness_tool_roles::{EmbeddedComponent, load_component_bytes, load_embedded_component, metered_engine};
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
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
pub use policy::HostedPolicyComponent;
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
    policy: Option<Arc<HostedPolicyComponent>>,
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
    HostedGuest::from_path(component, None)?
        .serve_stdio(registry, model, limits, hook)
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
    HostedGuest::from_path(component, None)?
        .serve(registry, model, input, output, limits, hook)
        .await
}

/// Prepared code shared by independent hosted connections. Each call to
/// [`Self::serve`] creates its own store, approvals, model route and deadline.
pub struct HostedGuest {
    component: Component,
    policy: Option<Arc<HostedPolicyComponent>>,
}

impl HostedGuest {
    /// Load a guest from a trusted release build using the metered engine.
    ///
    /// # Errors
    /// Returns an error for a malformed guest or forbidden imports.
    pub fn embedded(guest: &EmbeddedComponent<'_>) -> anyhow::Result<Self> {
        let engine = metered_engine()?;
        Ok(Self {
            component: load_embedded_component(&engine, guest)?,
            policy: None,
        })
    }

    /// Read the selected file once. Only identical Wasm can use release code.
    ///
    /// # Errors
    /// Returns a read, compilation or import error for the selected guest.
    pub fn from_path(path: &Path, release: Option<&EmbeddedComponent<'_>>) -> anyhow::Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        // Wasmtime would parse anything else as text and quote it in its error.
        anyhow::ensure!(
            bytes.starts_with(b"\0asm"),
            "{} is not a WebAssembly binary",
            path.display()
        );
        if let Some(guest) = release.filter(|guest| guest.wasm() == bytes) {
            return Self::embedded(guest);
        }
        let engine = metered_engine()?;
        Ok(Self {
            component: load_component_bytes(&engine, &path.display().to_string(), &bytes)?,
            policy: None,
        })
    }

    /// Requires the guest to import the matching policy interface before a turn can start.
    ///
    /// # Errors
    /// Refuses older guests that cannot consult the selected policy.
    pub fn with_policy(mut self, policy: HostedPolicyComponent) -> anyhow::Result<Self> {
        if policy.is_context_policy() {
            require_bridge(
                self.component.engine(),
                &self.component,
                constants::HOSTED_CONTEXT_POLICY,
                "hosted context policy",
                &["plan-fit", "plan-overflow"],
            )?;
            require_bridge(
                self.component.engine(),
                &self.component,
                constants::HOSTED_POLICY_CONFIG,
                "hosted policy config",
                &["capabilities"],
            )?;
        } else {
            require_bridge(
                self.component.engine(),
                &self.component,
                constants::HOSTED_POLICY,
                "hosted policy",
                &["history-budget", "recover-overflow"],
            )?;
        }
        self.policy = Some(Arc::new(policy));
        Ok(self)
    }

    /// Run a single connection over this process's standard streams.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::serve`].
    pub async fn serve_stdio(
        &self,
        registry: Vec<u8>,
        model: HostedModel,
        limits: HostedLimits,
        hook: Option<HostedHook>,
    ) -> anyhow::Result<()> {
        self.serve(
            registry,
            model,
            wasmtime_wasi::cli::stdin(),
            wasmtime_wasi::cli::stdout(),
            limits,
            hook,
        )
        .await
    }

    /// Instantiate a fresh guest and run one connection with its own limits.
    ///
    /// # Errors
    /// Refuses missing hook imports, traps and exhausted budgets without retries.
    pub async fn serve(
        &self,
        registry: Vec<u8>,
        model: HostedModel,
        input: impl AsyncRead + Send + Sync + Unpin + 'static,
        output: impl AsyncWrite + Send + Sync + Unpin + 'static,
        limits: HostedLimits,
        hook: Option<HostedHook>,
    ) -> anyhow::Result<()> {
        let component = &self.component;
        let engine = component.engine();
        if hook.is_some() {
            require_bridge(
                engine,
                component,
                constants::HOSTED_HOOKS,
                "lifecycle hooks",
                &constants::HOOK_METHODS,
            )?;
        }
        let linker = linker(engine)?;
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
            policy: self.policy.clone(),
            admission,
            deadline,
        };
        let mut store = Store::new(engine, state);
        store.limiter(|state| &mut state.limits);
        limits.configure(&mut store)?;
        limits::drive(deadline, async {
            let instance = bindings::HostedAcp::instantiate_async(&mut store, component, &linker).await?;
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
}

fn require_bridge(
    engine: &Engine,
    component: &Component,
    name: &str,
    description: &str,
    methods: &[&str],
) -> anyhow::Result<()> {
    let world = component.component_type();
    let Some(ComponentItem::ComponentInstance(interface)) = world.get_import(engine, name).map(|item| item.ty) else {
        anyhow::bail!("the hosted guest does not import {description}");
    };
    for method in methods {
        anyhow::ensure!(
            matches!(
                interface.get_export(engine, method).map(|item| item.ty),
                Some(ComponentItem::ComponentFunc(_))
            ),
            "missing {name} import: {method}"
        );
    }
    Ok(())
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
    bindings::trogonstack::trogonai::hosted_policy::add_to_linker::<_, HasSelf<HostedState>>(&mut linker, |state| {
        state
    })?;
    bindings::trogonstack::trogonai::hosted_context_policy::add_to_linker::<_, HasSelf<HostedState>>(
        &mut linker,
        |state| state,
    )?;
    bindings::trogonstack::trogonai::hosted_policy_config::add_to_linker::<_, HasSelf<HostedState>>(
        &mut linker,
        |state| state,
    )?;
    Ok(linker)
}
